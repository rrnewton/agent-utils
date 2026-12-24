//! Tell the coordinator when a registered agent needs a human (`agentctl watch-agents`).
//!
//! `agentctl watch` keeps the coordinator's environment alive; this watch keeps an eye on
//! the agents themselves. Every pass it lists the registry, reads each running agent's
//! visible screen, and classifies the agent as at a harness approval or permission prompt,
//! finished with a verdict, idle without one, stalled, dead, or healthy. A condition that
//! holds past its threshold becomes one notice to the coordinator, sent through the same
//! durable queue as `agentctl send`, so a busy coordinator loses nothing: the notice waits in
//! its queue. Finishes and status-file requests ride the same per-recipient
//! digest as the other episodes (#3014 agentctl-notice-digest): the first
//! routine notice after a quiet period goes in that pass, later routine
//! digests are spaced by `--min-notice-interval`, and a blocked agent, a
//! `BLOCKED:` verdict, a dead agent, or a red alert bypasses the interval
//! with the pending routine lines in the same message. Safety side notices
//! with their own routing and owner alarms stay direct. Digest sends and
//! unsent notices withdrawn are recorded best-effort in the state
//! directory's `digest-ledger/` (#3019 agentctl-digest-ledger), keys and
//! due times only, so the digest's delay can be measured after the fact.
//!
//! "Working" is not one state (#570 agent-progress-monitoring). The watcher masks the harness's
//! running-turn timer before it compares screens, so a clock that ticks is not mistaken for
//! output, and looks under the agent's pinned harness process in `/proc`
//! ([`crate::work_state`]): a working agent is then progressing (a tool uses CPU or moves bytes,
//! or the screen or token counter moves), blocked (its tool sleeps, on a file lock whose holder
//! the notice names, terminal input, a network socket, a pipe or an idle child), silent (no tool
//! runs and nothing moves), past the p95 of a gate step's recorded history, looping (the same
//! command or error over and over, or a retry banner), or inside a turn that has run for hours
//! with input queued behind it that the harness will not submit until the turn ends. A declared
//! progress metric ([`crate::progress_metric`]) that stops moving is reported even while all of
//! that activity continues.
//!
//! The watcher never answers a prompt and never types into any agent except the coordinator,
//! with opt-in exceptions: `--auto-recover` retries only verified transient availability errors,
//! and an agent named with `--auto-deliver` whose long turn holds queued
//! input has that turn interrupted and the input submitted. Its episode memory (when each condition was first seen, whether it was
//! already reported, notices still waiting to be sent) is persisted after every pass, so
//! restarting the watcher does not report the same episode twice.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent::{AgentError, DrainOptions, QueueMessageState, SendKind};

mod bridge_alerts;
mod digest_ledger;
mod finished;
mod tier0;
pub use bridge_alerts::{
    BridgeAlertFacts, BridgeAlertRequest, BridgeAlertSettings, BridgeDiscoveryFact, BridgeFact,
    BridgeRead, BridgeRecordFact, BridgeRequestFact, BridgeRosterFact, BridgeStateFact,
};
pub use finished::{ControlFact, ControlFacts, StampOutcome, StampRequest};
#[path = "agent_watch_recovery.rs"]
mod recovery;
#[path = "agent_watch_teams.rs"]
mod teams;
use crate::status_requests;
use crate::subagents::{controller_of, queue_drain_row_ok, ManagedAgents, ManagedApi};
use recovery::recover_due;

/// Schema of the persisted watcher state and of the per-pass report.
pub const STATE_SCHEMA: &str = "agentctl-agent-watch/v1";

/// Visible screen lines read per agent per pass.
pub(crate) const SCREEN_LINES: usize = 200;
/// Bottom screen lines scanned for an approval or permission prompt. Harnesses draw
/// prompts at the bottom of the screen; scanning the whole transcript would match an
/// agent merely discussing a prompt.
const PROMPT_WINDOW_LINES: usize = 12;
/// Bottom screen lines scanned for a completion marker on a screen that draws no reply bullets.
const MARKER_WINDOW_LINES: usize = 30;
/// Characters kept of a proving line quoted in a notice.
const QUOTED_LINE_CHARS: usize = 160;
/// Scoped processes one background notice lists by PID, with the
/// whole count named (#3048): a shared cgroup can hold every lane on
/// the host, and a notice is one line an operator can check.
const SCOPED_PIDS_LISTED: usize = 8;
/// Seconds a reported finish of an agent no longer listed is remembered.
const FINISHED_MEMORY_SECONDS: f64 = 3600.0;
/// Seconds the coordinator is given to accept a notice before it simply stays queued.
const NOTICE_READY_SECONDS: u64 = 10;
/// How long an automated notice may wait untyped before the queue sets it aside
/// (#1157 automated-notice-ttl): a notice older than this describes state a later
/// pass has already superseded, and typing it into an unblocked coordinator is
/// the flood this prevents. Senders with their own period use that instead.
const NOTICE_TTL: Duration = Duration::from_secs(3600);

type Result<T> = std::result::Result<T, AgentError>;

/// Write one line of the watcher's log to standard error, opening with the UTC time it was
/// written (`2026-10-28T17:26:00Z`), so a journal or a redirected log says when each line
/// happened and how long an outage lasted.
fn log(message: impl std::fmt::Display) {
    eprintln!(
        "{} agentctl watch-agents: {message}",
        log_stamp(SystemTime::now())
    );
}

fn log_stamp(at: SystemTime) -> String {
    let ms = u64::try_from(
        at.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    format!(
        "{}T{}",
        crate::inbox::utc_date(ms),
        crate::inbox::utc_clock(ms)
    )
}

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// How `agentctl watch-agents` was asked to run.
#[derive(Clone, Debug)]
pub struct WatchAgentsOptions {
    /// Registered name of the coordinator that receives notices.
    pub coordinator: String,
    /// Seconds between two passes.
    pub interval: Duration,
    /// Run one pass, print it, and exit.
    pub once: bool,
    /// Report only: send no notice.
    pub check_only: bool,
    /// How long an approval or permission prompt may hold before it is reported; zero reports it
    /// in the pass that first sees it.
    pub approval: Duration,
    /// How often, between full passes, the watched agents' visible rows are read for a blocked
    /// agent alone ([`blocked_finding`]); zero, or a period not shorter than `interval`, turns
    /// the quick check off.
    pub blocked_check: Duration,
    /// How long an agent may sit idle without a verdict before it is reported.
    pub idle: Duration,
    /// How long an agent may sit idle with a verdict, its screen unchanged, before it is
    /// reported finished; zero reports it in the pass that first sees it.
    pub child_done: Duration,
    /// How long a working agent may show no new output before it is reported.
    pub stall: Duration,
    /// How long a running record's harness may be unreachable before it is reported dead.
    pub dead: Duration,
    /// Line prefixes that count as a verdict, such as `DONE:` and `BLOCKED:`.
    pub markers: Vec<String>,
    /// Minimum seconds between two messages to the coordinator; notices batch and wait.
    pub min_notice_interval: Duration,
    /// Where `agent-watch-state.json` and `agent-watch.json` are written
    /// (default `$XDG_STATE_HOME/agentctl/agent-watch`).
    pub state_dir: Option<PathBuf>,
    /// The registry's landing queue (`agentctl hold`), read when a child finishes so its
    /// notice can say who lands next; `None` leaves notices without that line.
    pub landing_queue: Option<PathBuf>,
    /// How long a sender may wait for an agent's lifecycle lock before the jam is reported;
    /// zero turns the check off.
    pub delivery_wait: Duration,
    /// How long a chat-bridge (owner) request may wait undelivered in a registered agent's queue
    /// before the coordinator is told why, and again every as long until it is delivered; zero
    /// turns the check off (#720 agentctl-muse-stale-draft).
    pub owner_stuck: Duration,
    /// How long a turn may run, with input queued behind it, before it is reported.
    pub turn: Duration,
    /// How long a tool call that set no timeout, and that its harness does not bound, may run
    /// (per the harness's transcript) before it is reported.
    pub untimed_tool: Duration,
    /// When a stuck agent's turn is interrupted so input queued for it is delivered.
    pub auto_deliver: AutoDeliver,
    /// Agents opted into bounded transient-failure recovery.
    pub auto_recover: Vec<String>,
    /// How many times in a row the same command or error must show to count as a loop.
    pub loop_repeats: usize,
    /// How long a loop or a retry banner may hold before it is reported.
    pub loop_hold: Duration,
    /// Recorded gate step durations, for a step running past its p95.
    pub step_history: crate::work_state::StepHistory,
    /// A queued prompt pending longer than this is reported with its age (#804
    /// agentctl-queue-only-drain); every pass also drains the queues.
    pub queue_stale: Duration,
    /// Who is told, in order, about the coordinator's own queue or composer, which a notice
    /// must never wait in (#844 watch-notice-route): another coordinator or a liaison agent.
    /// With none reachable, the watcher logs the notice and raises one owner alarm.
    pub notice_fallback: Vec<String>,
    /// Agents treated as standing for this watcher only (`--standing NAME`), besides those whose
    /// record says so (#901 watch-standing-agents).
    pub standing: Vec<String>,
    /// Agent woken with health-sweep findings (#3100 slice 3); None is off.
    /// Notify only: the sweep never stops, restarts or designates anyone.
    pub health_monitor: Option<String>,
    /// Turn the bridge-down check off for this run (#3059). It then
    /// reads nothing at all, settings included.
    pub no_bridge_alerts: bool,
    /// How long owner work may be held in bridge state before the
    /// bridge-down alert; zero means no age bound, never off.
    pub bridge_undelivered: Duration,
    /// Budget for bridge state reads alone, outside the pass budget.
    pub bridge_check_budget: Duration,
    /// The configured owner-alarm bridge, when one is named.
    pub owner_alarm_bridge: Option<PathBuf>,
    /// Profile for automatic rechecked-coordinator turnover; None is off.
    pub health_turnover_profile: Option<String>,
    /// Registry pacing policy (#3131): tier0 and its deadlines.
    pub pacing: agent_queue::pacing::Policy,
}

/// The auto-interrupt policy (#574 harness-adapters): the watcher interrupts an agent's turn
/// and delivers the input queued for it only when every one of these holds:
///
/// * input is queued for it, in its harness's queue or in agentctl's;
/// * it has made no progress on at least `checks` consecutive passes spanning at least `after`
///   (`urgent_after` when queued input is marked urgent): its screen did not change (the turn
///   timer and the queued-input block masked), no tool or gate step under it used CPU or moved
///   bytes, and its transcript recorded nothing new;
/// * its tools could be sampled from /proc at all, so a progressing tool is ruled out, however
///   long it has run;
/// * no approval prompt and no operator draft shows;
/// * it is not opted out, and it was not auto-interrupted within `after`.
#[derive(Clone, Debug)]
pub struct AutoDeliver {
    /// How long without progress; zero turns the policy off.
    pub after: Duration,
    /// Consecutive passes without progress.
    pub checks: u32,
    /// How long without progress when queued input is marked urgent.
    pub urgent_after: Duration,
    /// Agents never auto-interrupted.
    pub opt_out: Vec<String>,
}

impl AutoDeliver {
    /// The policy turned off.
    #[must_use]
    pub fn off() -> Self {
        Self {
            after: Duration::ZERO,
            checks: 2,
            urgent_after: Duration::ZERO,
            opt_out: Vec::new(),
        }
    }
}

impl WatchAgentsOptions {
    fn threshold(&self, kind: EpisodeKind) -> Duration {
        match kind {
            EpisodeKind::Stuck(_) => Duration::ZERO,
            EpisodeKind::ApprovalPrompt => self.approval,
            EpisodeKind::IdleNoVerdict | EpisodeKind::ApiError => self.idle,
            EpisodeKind::ChildDone => self.child_done,
            EpisodeKind::Stalled
            | EpisodeKind::ToolBlocked
            | EpisodeKind::StreamSilent
            | EpisodeKind::BackgroundWait => self.stall,
            EpisodeKind::Dead => self.dead,
            EpisodeKind::TurnQueued => self.turn,
            EpisodeKind::Looping => self.loop_hold,
            EpisodeKind::UntimedTool => self.untimed_tool,
            // Each carries its own window: the step's p95, the metric's declared hours; an
            // auto-interrupt is news at once.
            EpisodeKind::OverExpected | EpisodeKind::NoProgress | EpisodeKind::AutoInterrupt => {
                Duration::ZERO
            }
        }
    }
}

/// One condition that wants a human. Serialized spellings are the report's contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EpisodeKind {
    /// Typed harness failure; only transient availability failures permit opt-in recovery.
    Stuck(crate::stuck::StuckCause),
    /// The agent sits at a harness approval, permission, or trust prompt.
    ApprovalPrompt,
    /// The agent went idle or done without a verdict marker in its last reply.
    IdleNoVerdict,
    /// The agent's last turn ended on a typed failure (#2523, #3091): a
    /// model-provider error its transcript records, or a headless
    /// wrapper's typed `turn.completed` error. It has sat idle since.
    ApiError,
    /// The agent is marked working but its screen has not changed.
    Stalled,
    /// The record says running but the harness cannot be reached.
    Dead,
    /// The agent went idle or done with a verdict marker in its last reply.
    ChildDone,
    /// The agent has been inside one turn past `--turn-minutes` with input queued behind it.
    TurnQueued,
    /// The agent's declared progress metric has not moved for its declared hours while it works.
    NoProgress,
    /// A tool or gate step under the agent has used no CPU and moved no bytes past the stall
    /// threshold, and the kernel says what it waits on.
    ToolBlocked,
    /// No tool runs and neither the transcript nor the token counter has moved.
    StreamSilent,
    /// A gate step has run past the p95 of its recorded history.
    OverExpected,
    /// The same command or error repeats, or a retry banner holds.
    Looping,
    /// The agent waits on background work that is gone or idle.
    BackgroundWait,
    /// A tool call that set no timeout has run past `--untimed-tool-minutes`, per the harness's
    /// transcript.
    UntimedTool,
    /// The watcher interrupted a stuck turn to deliver the input queued for it.
    AutoInterrupt,
}

impl EpisodeKind {
    /// Stable machine-readable spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stuck(cause) => cause.as_str(),
            Self::ApprovalPrompt => "approval-prompt",
            Self::IdleNoVerdict => "idle-no-verdict",
            Self::ApiError => "api-error",
            Self::Stalled => "stalled",
            Self::Dead => "dead",
            Self::ChildDone => "child-done",
            Self::TurnQueued => "turn-queued",
            Self::NoProgress => "no-progress",
            Self::ToolBlocked => "tool-blocked",
            Self::StreamSilent => "stream-silent",
            Self::OverExpected => "over-expected",
            Self::Looping => "looping",
            Self::BackgroundWait => "background-wait",
            Self::UntimedTool => "untimed-tool",
            Self::AutoInterrupt => "auto-interrupt",
        }
    }

    /// Whether the agent is blocked until someone acts: at an approval, permission or trust
    /// prompt, or refused by a guardrail (an unsafe command held for an operator, a safety
    /// refusal). Such a notice is not held by `--min-notice-interval`, and the quick check
    /// between passes looks for these alone.
    #[must_use]
    pub const fn is_blocked(self) -> bool {
        matches!(
            self,
            Self::ApprovalPrompt
                | Self::Stuck(
                    crate::stuck::StuckCause::UnsafeCommand
                        | crate::stuck::StuckCause::SafetyRefusal
                        | crate::stuck::StuckCause::ContextLength
                        | crate::stuck::StuckCause::ProviderFailureChain
                        | crate::stuck::StuckCause::IncompleteResponse
                )
        )
    }

    /// Whether this kind is an idle episode whose warning escalates with age
    /// (#2995 agentctl-idle-warnings): the configured threshold, 4 hours,
    /// 12 hours, and a red alert over 24 hours. An API error that ended the
    /// turn leaves the agent just as idle, so it escalates the same way.
    const fn idle_escalation(self) -> bool {
        matches!(self, Self::IdleNoVerdict | Self::ApiError | Self::ChildDone)
    }

    /// Whether a notice of this kind is its detail alone: one line that already says what is
    /// wrong, such as `gate step Y blocked 40 min: ... held by ...`.
    const fn self_describing(self) -> bool {
        matches!(
            self,
            Self::TurnQueued
                | Self::ApiError
                | Self::NoProgress
                | Self::ToolBlocked
                | Self::StreamSilent
                | Self::OverExpected
                | Self::Looping
                | Self::BackgroundWait
                | Self::UntimedTool
                | Self::AutoInterrupt
        )
    }

    fn describe(self, options: &WatchAgentsOptions) -> String {
        let minutes = |duration: Duration| duration.as_secs() / 60;
        match self {
            Self::Stuck(cause) => format!("harness stopped: {} (operator attention required unless transient recovery is enabled)", cause.as_str()),
            Self::ApprovalPrompt => format!(
                "at a harness approval or permission prompt for over {} minutes",
                minutes(options.approval)
            ),
            Self::ApiError => format!(
                "idle for over {} minutes after a model-provider error ended its turn",
                minutes(options.idle)
            ),
            Self::IdleNoVerdict => format!(
                "idle for over {} minutes without a {} verdict",
                minutes(options.idle),
                options.markers.join(" or ")
            ),
            Self::Stalled => format!(
                "working, or idle while its screen shows work running, with no new output for over {} minutes",
                minutes(options.stall)
            ),
            Self::Dead => format!(
                "unreachable for over {} minutes while its record says running",
                minutes(options.dead)
            ),
            Self::ChildDone => "finished its turn with a verdict".to_owned(),
            Self::TurnQueued => format!(
                "inside one turn for over {} minutes with input queued behind it",
                minutes(options.turn)
            ),
            Self::NoProgress => "working while its declared progress metric stands still".to_owned(),
            Self::ToolBlocked => format!(
                "a tool or gate step blocked for over {} minutes",
                minutes(options.stall)
            ),
            Self::StreamSilent => format!(
                "working with no tool running and no output or tokens for over {} minutes",
                minutes(options.stall)
            ),
            Self::OverExpected => "a gate step running past its recorded p95".to_owned(),
            Self::Looping => format!(
                "repeating one command or error, or retrying, for over {} minutes",
                minutes(options.loop_hold)
            ),
            Self::BackgroundWait => "waiting on background work that is gone or idle".to_owned(),
            Self::UntimedTool => format!(
                "a tool call with no timeout running for over {} minutes",
                minutes(options.untimed_tool)
            ),
            Self::AutoInterrupt => "interrupted to deliver input queued behind a stuck turn".to_owned(),
        }
    }

    /// The notice line for one agent.
    fn line(self, agent: &str, detail: &str, options: &WatchAgentsOptions) -> String {
        if self.self_describing() {
            format!("- {agent}: {detail}")
        } else {
            format!("- {agent}: {} ({detail})", self.describe(options))
        }
    }
}

/// What one pass observed about one agent. The episode logic reads only this, so tests
/// drive it with fixtures instead of a terminal server.
#[derive(Clone, Debug)]
pub struct Observation {
    /// Registered agent name.
    pub name: String,
    /// Live agent state (`working`, `idle`, `done`, ...), or `gone` when a running
    /// record's harness could not be reached.
    pub status: String,
    /// Visible screen text, when it could be read.
    pub screen: Option<String>,
    /// Whether the agent has ever confirmed a delivery (its queue's processed set is
    /// non-empty). An agent that was never sent work is idle legitimately.
    pub has_delivered: bool,
    /// Whether prompts still wait in the agent's queue. Idle with work queued is the
    /// delivery path's business, not a missing verdict.
    pub has_pending: bool,
    /// Probe detail carried into a notice, such as the error that made it `gone`.
    pub detail: String,
    /// The agent to tell about this one, when it is not the coordinator: the nearest reachable
    /// agent up its `managed_by` chain.
    pub recipient: Option<String>,
    /// The agent's agentctl queue, read against the screen's running turn.
    pub backlog: crate::turn_state::Backlog,
    /// What runs under the agent's pinned harness process, when it could be sampled.
    pub work: Option<crate::work_state::WorkSample>,
    /// The agent's declared progress metric, read this pass.
    pub progress: Option<crate::progress_metric::Reading>,
    /// The harness the record names (`claude`, `codex`, `muse`, ...).
    pub harness: Option<String>,
    /// What the harness's own transcript says the agent is doing, when it could be found.
    pub transcript: Option<Activity>,
    /// For a headless agent (`#589 headless-watch`), what its event log shows; it has no
    /// screen, so this replaces `screen` in every judgement.
    pub headless: Option<crate::headless::watch::View>,
    /// A standing agent (`agentctl set NAME --standing`, or `watch-agents --standing NAME`)
    /// rests idle between requests by design: it gets no idle-without-verdict episode (#901).
    pub standing: bool,
    /// The record's explicit pinned flag. Pinning is display/ordering
    /// classification, never an idle-warning exception (#2995): only
    /// `standing` records that idleness is expected. It is reported on the
    /// episode row and otherwise ignored here; thread pinning is a tab-order
    /// read the watcher never receives at all.
    pub pinned: bool,
    /// The record token the status row carried when this lane was
    /// checked, before its screen or log was read. A finished stamp
    /// is bound to this generation, never to whatever a control
    /// view built after the checks happens to name; `None` is a row
    /// that named no token (unreadable, or a fixture), and no stamp
    /// or clear is attempted without one.
    pub record_token: Option<String>,
    /// Observed only so a finish can be stamped: a paused lane gets
    /// no ordinary episode, notice, or intervention, because
    /// pausing is an explicit decision that it may sit, but a paused
    /// manager that already finished mustn't keep authorizing
    /// reports until somebody unpauses it.
    pub finish_only: bool,
    /// A `gone` status the backend proved, rather than one a probe
    /// error left unjudged: Herdr or tmux positively named the pane,
    /// tab, or workspace missing, or a headless wrapper proved not
    /// running. `gone` alone is only `unknown` beside a probe error,
    /// which is what every transient Herdr failure records too, so a
    /// verdict stamp mustn't treat the two as one.
    pub proved_gone: bool,
}

use crate::harness::transcript::Activity;

/// Prompt phrases, lowercased, matched against the bottom of the screen: every harness's
/// approval, permission and trust phrases ([`crate::harness::approval_patterns`]).
use crate::harness::approval_patterns;

/// What a screen says about an agent that cannot go on until someone acts: a typed harness
/// failure ([`crate::stuck::classify`], such as a guardrail refusal or exhausted quota), else an
/// approval, permission or trust prompt at the bottom ([`approval_prompt_line`]). This is the one
/// table of blocked-agent patterns: a full pass, the quick check between passes, and any other
/// reader that alerts on a blocked agent read the screen through it. `harness` gates only
/// the Muse peer dialog (#2436); the typed failures and the union of generic approval
/// phrases stay ungated.
pub(crate) fn blocked_finding(
    screen: &str,
    harness: Option<&str>,
) -> Option<(EpisodeKind, String)> {
    if let Some(cause) = crate::stuck::classify(screen) {
        // Repeated pink rows are the dead-lane shape (#3100): name the count
        // so a notice distinguishes a blip from a stack of failures.
        let repeated = crate::stuck::repeated_model_failures(screen);
        let detail = if repeated >= 2 {
            format!(
                "{} ({repeated} model-failed rows in the last window)",
                cause.as_str()
            )
        } else {
            cause.as_str().to_owned()
        };
        return Some((EpisodeKind::Stuck(cause), detail));
    }
    approval_prompt_line(screen, harness).map(|line| (EpisodeKind::ApprovalPrompt, line))
}

/// [`blocked_finding`], plus one harness's own question and picker forms
/// ([`crate::harness_tui::HarnessTui::classify`]): a multiple-choice question
/// whose text carries no approval phrase (Claude's AskUserQuestion, Muse's
/// request_user_input, Codex approval) still parks the turn until a person
/// answers at the terminal (#1158 coordinator-never-blocks). Used for the
/// designated coordinator, whose notice can never wait in its own queue.
pub(crate) fn blocked_finding_for(
    screen: &str,
    harness: Option<&str>,
) -> Option<(EpisodeKind, String)> {
    // An owner-only hook confirmation (#1784) is named with the first line
    // of its reason, not the bare "Do you want to proceed?" approval line.
    if let Some(view) = crate::harness_tui::harness_tui(harness) {
        let view = view.classify(screen);
        if let Some(question) = &view.question {
            if question
                .text
                .to_lowercase()
                .contains("requires confirmation")
            {
                return Some((EpisodeKind::ApprovalPrompt, question.text.trim().to_owned()));
            }
        }
    }
    if let Some(finding) = blocked_finding(screen, harness).filter(|(kind, _)| kind.is_blocked()) {
        return Some(finding);
    }
    let view = crate::harness_tui::harness_tui(harness)?.classify(screen);
    match view.state {
        crate::harness_tui::State::BlockingQuestion => Some((
            EpisodeKind::ApprovalPrompt,
            view.question
                .as_ref()
                .filter(|question| !question.text.trim().is_empty())
                .map_or_else(
                    || crate::harness_tui::blocked_hint(&view),
                    |question| question.text.trim().to_owned(),
                ),
        )),
        crate::harness_tui::State::MenuOrPicker => Some((
            EpisodeKind::ApprovalPrompt,
            "a menu or picker prompt is showing".to_owned(),
        )),
        _ => None,
    }
}

/// Whether a pane of `harness` can be at Muse's peer dialog (#2436
/// agentctl-peer-detector-harness-gate): a Muse pane, the literal
/// unknown harness, or one nobody named (`None` or empty, so a record or
/// pane that did not say stays guarded by the strict shape). Any other
/// named harness is known not to be Muse — `agy` has no TUI adapter,
/// but a named agy pane still cannot show Muse's dialog — so it skips
/// the peer leg rather than reading a quote of it as a prompt.
fn may_show_muse_peer_dialog(harness: Option<&str>) -> bool {
    matches!(harness, None | Some("" | "muse"))
        || harness.is_some_and(crate::unknown_harness::is_unknown)
}

/// The prompt line at the bottom of `screen`, trimmed and bounded, when one is showing.
/// `harness` gates only the Muse peer dialog ([`may_show_muse_peer_dialog`]); the union
/// of generic approval phrases below it stays ungated.
pub(crate) fn approval_prompt_line(screen: &str, harness: Option<&str>) -> Option<String> {
    if may_show_muse_peer_dialog(harness) {
        if let Some(peer) = peer_approval_prompt_line(screen) {
            return Some(peer);
        }
    }
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.len().saturating_sub(PROMPT_WINDOW_LINES);
    lines[start..].iter().rev().find_map(|line| {
        let lowered = line.to_ascii_lowercase();
        approval_patterns()
            .iter()
            .any(|pattern| lowered.contains(pattern))
            .then(|| line.trim().chars().take(QUOTED_LINE_CHARS).collect())
    })
}

/// Muse's peer-approval dialog choices, in the order the dialog draws them.
const PEER_APPROVAL_CHOICES: [&str; 4] = [
    "Allow once",
    "Reject once",
    "Allow for this session",
    "Block",
];

/// The Muse peer-approval dialog at the bottom of `screen` (#974
/// muse-peer-approval-prompt): a `Message from <peer>` heading with its choices
/// (`Allow once / Reject once / Allow for this session / Block`). Allowing a peer
/// is a human decision, so this only names the dialog; nothing answers it (the
/// #2421 deny sweep reports it only).
///
/// The shape is the live dialog's, not its words (#2436): no Muse editor is
/// drawn, the menu is the last contiguous run of option rows on the screen —
/// at least two, each carrying its own known choice exactly (ASCII case
/// aside), numbered contiguously, at most one cursor — a `Message from `
/// heading stands above it within the 24 rows ending at the menu (the
/// message between is free text), and below the menu only the #2421 tail,
/// with Muse's known terminals panel allowed between the closing rule and
/// the status line
/// ([`crate::harness_tui::muse::live_peer_dialog_tail`]; the command form,
/// whose recognition sends a key, keeps the strict tail). So a doc comment
/// naming the heading and all four choices, or a capture quoted above an
/// idle editor, is not the dialog, while a partial screen
/// showing two or three rows still is. The returned line names the dialog
/// and the choices actually seen, focused or not (before a Down key focuses
/// the menu the choices are drawn with no focus marker). A new Muse hint, or
/// a status row with no ` · `, will miss the dialog: the #2421 command form
/// already takes that risk, and no unrecorded hint is invented here.
pub(crate) fn peer_approval_prompt_line(screen: &str) -> Option<String> {
    let clean = crate::harness_tui::plain(screen);
    // The live dialog stands where the editor would be, as in #2421.
    if crate::client::muse_verified_process_editor_rows(&clean).is_some() {
        return None;
    }
    let rows: Vec<&str> = clean.lines().collect();
    let last = rows.iter().rposition(|row| !row.trim().is_empty())?;
    let rows = &rows[..=last];
    // Locate and validate the menu and its tail before applying any row
    // budget: the tail proves the menu stands at the live bottom, however
    // many panel rows it holds, so the panel gets no say in the budget
    // below. Quoted option rows touching the menu join its run and fail
    // it; the real dialog puts a blank row before its menu.
    let end = rows
        .iter()
        .rposition(|row| crate::harness_tui::option_row(row, '⟩').is_some())?;
    let mut start = end;
    while start > 0 && crate::harness_tui::option_row(rows[start - 1], '⟩').is_some() {
        start -= 1;
    }
    if !crate::harness_tui::muse::live_peer_dialog_tail(&rows[end + 1..]) {
        return None;
    }
    let mut offered = Vec::new();
    let mut cursors = 0;
    let mut first = None;
    for (offset, row) in rows[start..=end].iter().enumerate() {
        let (option, selected) = crate::harness_tui::option_row(row, '⟩')?;
        cursors += usize::from(selected);
        let choice = PEER_APPROVAL_CHOICES.get(option.number.checked_sub(1)?)?;
        let first = *first.get_or_insert(option.number);
        if option.number != first + offset || !option.text.eq_ignore_ascii_case(choice) {
            return None;
        }
        offered.push(*choice);
    }
    if offered.len() < 2 || cursors > 1 {
        return None;
    }
    // The 24-row budget is the dialog's, ending at the menu: the hints,
    // rule, panel and status below it do not consume it, so a panel
    // cannot hide a dialog that fits, while a heading a longer message
    // pushed beyond it still misses. The nearest heading above the menu:
    // its row starts with the words, so a comment or tool output quoting
    // them does not count.
    let above = rows.get((end + 1).saturating_sub(24)..start)?;
    const HEADING: &str = "Message from ";
    let heading = above.iter().rev().find_map(|row| {
        let trimmed = row.trim();
        let prefix = trimmed.get(..HEADING.len())?;
        let rest = trimmed.get(HEADING.len()..)?;
        (prefix.eq_ignore_ascii_case(HEADING) && !rest.trim().is_empty()).then_some(trimmed)
    })?;
    let heading: String = heading.chars().take(QUOTED_LINE_CHARS).collect();
    Some(format!("{heading} (choices: {})", offered.join(" / ")))
}

/// Bullets a harness draws at column 0 to open an assistant block: Claude Code's `●` (`⏺`
/// in older builds), Muse's `◆`, and Codex's `•` ([`crate::harness::reply_bullets`]).
use crate::harness::reply_bullets;

/// `text` without the reply bullet and spacing that open it, when it has one.
fn strip_bullet(text: &str) -> &str {
    text.strip_prefix(reply_bullets())
        .map_or(text, |rest| rest.trim_start_matches([' ', '\u{a0}']))
}

/// Whether `line` opens an assistant block.
fn is_reply_row(line: &str) -> bool {
    line.starts_with(reply_bullets())
}

/// Whether `line` echoes a user turn in the transcript: Claude Code and Muse draw `❯ text`,
/// Codex `› text`, and older Claude Code builds `> text`. An empty composer is not one.
fn is_user_turn(line: &str) -> bool {
    crate::harness::user_turn_glyphs().iter().any(|glyph| {
        line.strip_prefix(*glyph).is_some_and(|rest| {
            rest.starts_with([' ', '\u{a0}']) && !rest.trim_matches([' ', '\u{a0}']).is_empty()
        })
    })
}

/// Whether `line` opens or continues a tool call's output rather than prose: Claude Code
/// draws `⎿` under a tool call and Muse `└`; the rows below are that output until the next
/// block opens.
fn is_tool_output(line: &str) -> bool {
    line.trim_start()
        .starts_with(crate::harness::tool_output_glyphs())
}

/// The verdict line of the agent's last reply, trimmed and bounded, when there is one.
///
/// The last reply runs from the first assistant block after the last user turn above the
/// newest block (so the composer under it, even with a draft or Codex's placeholder, is not
/// taken for a turn) to the bottom of the screen. A verdict is a prose line of that reply that
/// starts with a marker once its indentation and any reply bullet are stripped: a reply that
/// opens with `DONE:` reads `◆ DONE: ...` in Muse and `● DONE: ...` in Claude Code, and a long
/// reply puts that line far above the bottom. Tool output (under `⎿` or `└`) is not prose, so a
/// brief or a log the agent printed cannot finish its turn. The verdict is the first marker
/// line of the last block that has one, since a reply states its verdict first. With no user
/// turn in view the whole screen from the first block on is the last reply. An older turn's
/// verdict above a newer prompt does not count, and nor does a prompt's own text. A screen that
/// draws no reply bullet is read the old way: a marker starting a line near the bottom.
fn verdict_line(screen: &str, markers: &[String]) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let marked = |line: &str| {
        let text = strip_bullet(line.trim_start());
        markers
            .iter()
            .any(|marker| text.starts_with(marker.as_str()))
            .then(|| {
                text.trim_end()
                    .chars()
                    .take(QUOTED_LINE_CHARS)
                    .collect::<String>()
            })
    };
    let Some(newest) = lines.iter().rposition(|line| is_reply_row(line)) else {
        let start = lines.len().saturating_sub(MARKER_WINDOW_LINES);
        return lines[start..].iter().rev().find_map(|line| marked(line));
    };
    let turn = lines[..newest]
        .iter()
        .rposition(|line| is_user_turn(line))
        .map_or(0, |index| index + 1);
    let start = turn + lines[turn..].iter().position(|line| is_reply_row(line))?;
    let mut verdict = None;
    let mut block_verdict = None;
    let mut in_tool = false;
    for line in &lines[start..] {
        if is_reply_row(line) {
            verdict = block_verdict.take().or(verdict);
            in_tool = false;
        } else if is_tool_output(line) {
            in_tool = true;
        }
        if !in_tool && block_verdict.is_none() {
            block_verdict = marked(line);
        }
    }
    block_verdict.or(verdict)
}

/// Bottom screen lines scanned for a running turn.
const BACKGROUND_WINDOW_LINES: usize = 12;

// Claude Code's footer counts of background work and its scrolled-view pill (#574
// harness-adapters): read from every screen, since only Claude Code draws them.
use crate::harness::claude::{background_work, scrolled_below};

/// Whether a row near the bottom of `screen` says a turn is running: `esc to interrupt` as a
/// `·`-separated or parenthesized segment, as in Claude Code's footer
/// (`⏵⏵ auto mode on · 2 shells · esc to interrupt`) and its spinner row, or Muse's running row
/// above its composer (`◇ Calling tools (30s · esc to interrupt)`). Prose that merely mentions
/// the phrase is not a segment.
fn turn_running(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.len().saturating_sub(BACKGROUND_WINDOW_LINES);
    lines[start..].iter().any(|line| {
        line.split(['·', '(', ')'])
            .any(|segment| segment.trim() == "esc to interrupt")
    })
}

/// FNV-1a over `text`. Persisted hashes must read the same in every process, so the
/// standard library's per-process-keyed hasher cannot be used for them.
pub(crate) fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn screen_hash(screen: Option<&str>) -> u64 {
    // The leading byte keeps an unreadable screen distinct from an empty one. The running-turn
    // timer is masked: a clock that ticks every second is not new output (its token counter,
    // which moves only while the model streams, is kept).
    match screen {
        Some(text) => stable_hash(&format!("s{}", crate::turn_state::without_timer(text))),
        None => stable_hash("n"),
    }
}

/// One live episode: a condition first seen at `since`, reported at most once.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Episode {
    kind: EpisodeKind,
    since: f64,
    /// The episode's notice was durably queued for its recipient. A notice that is only owed
    /// (waiting in `pending`, or in a batch whose send has not succeeded) does not count.
    notified: bool,
    /// When that notice was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notified_at: Option<f64>,
    /// For `child-done`, the hash of the verdict line: a different verdict is a new turn,
    /// and so a new episode, even when no working pass was seen between the two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<u64>,
    /// For `child-done`, the harness turn this verdict belongs to, in transcript
    /// seconds (the turn's prompt, else its newest progress; a headless agent's
    /// turn number): the identity [`AgentMemory::child_done_verdict`] is keyed on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_stamp: Option<f64>,
    /// Seconds the condition may hold before it is due, when the finding sets its own (a gate
    /// step's p95, a progress metric's hours); otherwise the kind's threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window: Option<f64>,
}

/// The last counters seen for one tool or gate step, and when they last moved.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct WorkMark {
    cpu_ticks: u64,
    io_bytes: u64,
    changed_at: f64,
}

/// What the watcher remembers about one agent between passes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct AgentMemory {
    episode: Option<Episode>,
    /// A headless lane's undelivered-queue episode, beside a standing
    /// `child-done` episode rather than instead of it. The verdict and
    /// the wrapper's failure to deliver are different facts about
    /// different subjects, so neither ends the other: the finish keeps
    /// its stamp proof and idle escalations, and the queue raises its
    /// own `stalled` notice once per oldest-item clock. Optional and
    /// defaulted, so an older reader ignores it and older state starts
    /// with none (the next pass rebuilds it from the queue's own clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undelivered: Option<Episode>,
    screen_hash: u64,
    screen_changed_at: f64,
    /// Counters of each tool and gate step under the harness, by [`crate::work_state::WorkItem::key`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    work: BTreeMap<String, WorkMark>,
    /// When a tool or step last used CPU, moved bytes, started or ended.
    #[serde(default)]
    work_changed_at: f64,
    /// When the watcher first saw the current stretch of work (status working or a turn running).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    working_since: Option<f64>,
    /// Consecutive full passes that read the lane `working`. One
    /// pass is the flicker the episode code already knows about,
    /// so a finished stamp clears on sustained work, never on a
    /// single reading. Optional and defaulted: older state counts
    /// from zero, which only delays a clear by one pass.
    #[serde(default, skip_serializing_if = "is_zero")]
    working_passes: u32,
    /// Hash of the declared progress metric's last value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress_hash: Option<u64>,
    /// When the progress metric last changed (or was first read).
    #[serde(default)]
    progress_changed_at: f64,
    /// Hash of the screen with the turn timer and any queued-input block masked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quiet_hash: Option<u64>,
    /// The newest transcript progress seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript_progress: Option<f64>,
    /// The newest change seen to a related transcript (a sub-agent's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    related_progress: Option<f64>,
    /// When anything last showed the agent moving: that screen, its tools, its transcript.
    #[serde(default)]
    moved_at: f64,
    /// Consecutive passes, inside a turn, in which nothing moved.
    #[serde(default, skip_serializing_if = "is_zero")]
    still_passes: u32,
    /// When the watcher last interrupted the agent's turn under the auto-interrupt policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_interrupted_at: Option<f64>,
    /// Whom the last full pass would tell about the agent, when not the coordinator; the quick
    /// check between passes, which reads no registry, sends its notices there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route: Option<String>,
    /// The stale-display line last info-reported for this agent (#1991): the
    /// screen counts background work but no process runs under the harness.
    /// An unchanged line is never reported twice; a changed count or a live
    /// process clears it and the condition is judged afresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stale_background: Option<String>,
    /// When a notice about this agent being blocked last went out past the rate limit; it may
    /// do so once per `--min-notice-interval`, so a prompt that comes and goes is not a stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked_noticed_at: Option<f64>,
    /// The status the last full pass saw (`working`, `idle`, ...), so a pass can tell that the
    /// agent just went from working to idle (#862 watch-status-requests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_status: Option<String>,
    /// The `child-done` verdict last durably notified, whitespace-normalized
    /// (#1226 watch-verdict-dedupe): an unchanged verdict is never re-notified,
    /// however the screen changes around it. Kept apart from the live episode,
    /// which a transient pass may end and restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_done_verdict: Option<String>,
    /// The harness turn [`Self::child_done_verdict`] belongs to, when a
    /// transcript or a headless turn number names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_done_turn_stamp: Option<f64>,
    /// When [`Self::child_done_verdict`] was notified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_done_notified_at: Option<f64>,
    /// The turn end [`Self::child_done_verdict`] was timed from (#2995), so a
    /// later end with the same verdict text is a new finish even when the
    /// live episode was ended between the two. Absent in older state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_done_turn_end_at: Option<f64>,
    /// The idle-escalation level last notified for that finish (#2995), so a
    /// restarted episode does not repeat a 4-hour, 12-hour, or red warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_done_idle_level: Option<u8>,
    /// Turn-end identity and notified level of the live idle episode
    /// (#2995). Optional and defaulted: older state has none (its notified
    /// episode adopts the current end at level 0, the one notice an older
    /// watcher could send), and an older reader ignores the field -- no
    /// watcher state struct denies unknown fields, and no new episode kind
    /// is ever emitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idle_episode: Option<IdleEpisode>,
    /// The finish or idle-without-verdict notice last durably queued for one
    /// turn (#3014), whichever kind was read first, so the same turn read
    /// later as the other kind notices once per escalation level. Optional
    /// and defaulted: an older reader ignores it, and this build derives it
    /// from the older finish and idle fields when it is absent. A
    /// model-provider error is never recorded here; it stays distinct.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_notice: Option<TurnNotice>,
}

/// One turn's durably queued finish or idle-without-verdict notice (#3014).
#[derive(Clone, Debug, Deserialize, Serialize)]
struct TurnNotice {
    /// The harness turn end, when one was known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_end_at: Option<f64>,
    /// The highest escalation level durably queued for the turn.
    notified_level: u8,
    /// A finish was queued for the turn, not only idleness. Without a turn
    /// end only a notified finish suppresses the idle threshold.
    #[serde(default)]
    finish: bool,
    /// When the latest notice for the turn was queued.
    notified_at: f64,
    /// The agent was seen working after that notice. That ends the
    /// notice's suppression unless the exact turn end (or, for a finish,
    /// the same harness turn stamp) proves the working pass was only a
    /// flicker through the turn already told.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    seen_working: bool,
}

/// What an idle episode ([`EpisodeKind::idle_escalation`]) remembers beyond
/// [`Episode`] itself (#2995 agentctl-idle-warnings).
#[derive(Clone, Debug, Deserialize, Serialize)]
struct IdleEpisode {
    /// The live episode's kind; a state whose kind no longer matches the
    /// live episode is stale and ignored.
    kind: EpisodeKind,
    /// The harness turn end the episode is timed from, when one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_end_at: Option<f64>,
    /// The highest escalation level durably notified (0 threshold, 1 4 h,
    /// 2 12 h, 3 red over 24 h); a level still only owed does not count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notified_level: Option<u8>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// A condition one observation shows: its kind and the line proving it, and, when the condition
/// carries its own clock, when it began and how long it may hold.
struct Finding {
    kind: EpisodeKind,
    detail: String,
    since: Option<f64>,
    window: Option<f64>,
}

impl Finding {
    fn new(kind: EpisodeKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            since: None,
            window: None,
        }
    }

    fn timed(
        kind: EpisodeKind,
        detail: impl Into<String>,
        since: f64,
        window: Option<f64>,
    ) -> Self {
        Self {
            kind,
            detail: detail.into(),
            since: Some(since),
            window,
        }
    }
}

/// One notice that is owed to the coordinator and waiting to be durably queued for it.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct PendingNotice {
    agent: String,
    kind: EpisodeKind,
    since: f64,
    detail: String,
    /// For `child-done`, the landing-queue holders this finish releases, as `NAME (NOTE)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    next: Vec<String>,
    /// Who is told, when not the coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<String>,
    /// A manager could not take this notice, so it goes to the coordinator from now on,
    /// unless a later pass's tree routes the lane somewhere else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    redirected: bool,
    /// The manager whose batch couldn't take this notice. A reroute
    /// back to that same manager would only loop, so the notice
    /// stays with the sink while the tree still names it; a tree
    /// that names anyone else moves the notice there. Absent in
    /// older state, whose redirected notices keep the sink because
    /// nobody can prove whom they were redirected from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    redirected_from: Option<String>,
    /// For `turn-queued` under `--auto-deliver`, what interrupting the turn did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<String>,
    /// Failed solo sends an older watcher recorded for a `child-done`.
    /// A digest has its own retry, so this is read for state compatibility
    /// and otherwise left alone (#3014).
    #[serde(default, skip_serializing_if = "Retry::is_clear")]
    retry: Retry,
    /// For an idle episode, which escalation level this notice is (#2995);
    /// `None` for every other kind and for a notice an older watcher owed,
    /// which can only be the threshold level. Optional and defaulted, so an
    /// older reader ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idle_level: Option<u8>,
    /// When this notice became due (#3014), for digest order after the
    /// urgent lines. `None` in older state, which reads as oldest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    due_at: Option<f64>,
    /// The harness turn end an idle or finish notice was timed from
    /// (#3014), so its turn is known even if the live episode changes kind
    /// before the digest is queued. Optional and defaulted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_end_at: Option<f64>,
    /// For `child-done`, the harness turn stamp, kept for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_stamp: Option<f64>,
    /// The parked lane's review time, while this routine notice waits
    /// for it. A real hold rather than a due time: `due_at` only sorts
    /// digest lines, while both batch opening and the tier-0 flush
    /// exclude a notice whose hold hasn't passed. Optional and
    /// defaulted, so state an older watcher wrote reads unchanged and
    /// an older reader ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_before: Option<f64>,
    /// The review this notice waited for has passed, so its digest
    /// line is marked as the lane's parked review.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    parked_review: bool,
}

/// One status-file page owed to a digest (#3014). It is not an episode
/// kind: a new kind would make this state unreadable by the previous
/// build, which instead ignores this whole optional collection and pages
/// the still-unrecorded request its own way.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct PendingStatusPage {
    /// The request key: the agent and its heading hash.
    request: String,
    agent: String,
    heading: String,
    /// The page text flattened to the one digest line it rides as.
    detail: String,
    /// Pages recorded before this one; part of its identity, so a repage
    /// is a distinct notice from the page before it.
    pages_before: u32,
    /// When the page became due, for digest order.
    due_at: f64,
    /// Who is told, when not the coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<String>,
    /// A manager could not take this page, so it goes to the coordinator.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    redirected: bool,
}

impl PendingStatusPage {
    /// A pacing reminder riding the digest, not a status-file
    /// request: status pruning and rerouting must leave it alone,
    /// and sending it records no status page.
    fn is_pacing(&self) -> bool {
        self.request.starts_with("pacing:")
    }

    fn key(&self) -> String {
        format!("status-request:{}:{}", self.request, self.pages_before)
    }
}

/// The digest a status request last rode in (#3014), so a repage is not
/// queued while that copy still waits untyped. Optional state an older
/// reader ignores.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct StatusDigest {
    recipient: String,
    message_id: String,
}

impl PendingNotice {
    fn key(&self) -> String {
        let key = format!(
            "{}:{}:{}",
            self.agent,
            self.kind.as_str(),
            self.since as u64
        );
        // An escalation shares its episode's clock, so the level is part of
        // its identity; the threshold level keeps the legacy key, so a batch
        // or queue ID derived before an upgrade still names the same notice.
        match self.idle_level {
            Some(level) if level > 0 => format!("{key}:idle{level}"),
            _ => key,
        }
    }
}

/// The longest wait between two tries of one failed send.
const MAX_RETRY_SECONDS: f64 = 1800.0;

/// Failed sends of one message, and when it may be tried again: the pass interval after the
/// first failure, doubling with each further one up to [`MAX_RETRY_SECONDS`].
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Retry {
    #[serde(default)]
    failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Retry {
    fn is_clear(&self) -> bool {
        *self == Self::default()
    }

    fn waiting(&self, now: f64) -> bool {
        self.at.is_some_and(|at| now < at)
    }

    /// Record a failed send at `now` and return the seconds until the next try.
    fn failed(&mut self, now: f64, error: &str, options: &WatchAgentsOptions) -> f64 {
        let base = options.interval.as_secs_f64().max(1.0);
        let delay = (base * 2f64.powi(self.failures.min(16) as i32)).min(MAX_RETRY_SECONDS);
        self.failures += 1;
        self.at = Some(now + delay);
        self.error = Some(error.to_owned());
        delay
    }
}

/// A batch of notices recorded before its send is attempted (#3014); retried under the
/// same message ID, so a crash after queueing cannot send it twice or fold its notices
/// into a digest with the notices that became due meanwhile.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct InflightBatch {
    message_id: String,
    keys: Vec<String>,
    /// Who the batch is for, when not the coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<String>,
    #[serde(default, skip_serializing_if = "Retry::is_clear")]
    retry: Retry,
    /// How many times the batch moved to a fresh queue ID after repeated failures.
    #[serde(default, skip_serializing_if = "is_zero")]
    generation: u32,
}

/// Routine batches a recipient may have unconfirmed at once. A second one lets notices
/// past a batch whose own queue ID is stuck; more would only pile up while the recipient
/// itself is failing, to arrive as that many messages at once when it recovers. An urgent
/// notice is exempt: a dead or blocked agent must not wait behind stuck routine batches.
const BATCHES_PER_RECIPIENT: usize = 2;

/// Failed sends after which a batch moves to a fresh queue ID, so an ID that can never deliver
/// (stuck crossing the queue's injection barrier, or every requeue of it in the failed set) does
/// not keep its notices from the recipient for ever. If the old entry was delivered after all,
/// the notices are read twice, a lesser harm than never.
const REBATCH_AFTER_FAILURES: u32 = 4;

/// The queue ID of a batch: derived from its notices, its recipient, and its generation.
/// The batch itself is persisted before the send ([`send_batch`]), because the derived ID
/// alone cannot tell a restart which notices were in it once another notice is due.
fn batch_id(keys: &[String], recipient: Option<&str>, generation: u32) -> String {
    let mut text = match recipient {
        None => keys.join("\n"),
        Some(recipient) => format!("{recipient}\n{}", keys.join("\n")),
    };
    if generation > 0 {
        text.push_str(&format!("\ngeneration {generation}"));
    }
    format!("agent-watch-{:016x}", stable_hash(&text))
}

/// One agent's permission prompt under the deny sweep (#2421).
#[derive(Clone, Debug, Deserialize, Serialize)]
struct DenialEntry {
    /// Fingerprint of the prompt: kind, text and options.
    prompt: String,
    /// When the sweep first saw this prompt.
    since: f64,
    /// Refusals tried for it.
    #[serde(default)]
    attempts: u32,
    /// When the last refusal was tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_attempt: Option<f64>,
}

/// Refusals tried for one prompt before the sweep leaves it to the
/// blocked-prompt notice (#2421).
const MAX_DENY_ATTEMPTS: u32 = 2;
/// Seconds between two refusals of the same prompt (#2421).
const DENY_RETRY_SECONDS: f64 = 30.0;

/// The persisted watcher state.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct WatchState {
    agents: BTreeMap<String, AgentMemory>,
    pending: Vec<PendingNotice>,
    /// The one batch in flight, as builds before #669 watch-notice-delivery kept it. Read and
    /// moved into `batches`; written as a copy of the oldest batch, so an older build run on
    /// this state retries that batch under its own ID instead of queueing its notices again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inflight: Option<InflightBatch>,
    /// Every batch recorded before its send and still unconfirmed. Each is retried on its own
    /// schedule, so one that cannot be delivered holds up no other notice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    batches: Vec<InflightBatch>,
    /// When the coordinator was last sent a batch.
    last_notice_at: Option<f64>,
    /// When each other recipient was last sent a batch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    last_notice_by: BTreeMap<String, f64>,
    /// For each agent whose deliveries are jammed and were reported, when the jam was
    /// reported, so one jam is reported once.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    jams_reported: BTreeMap<String, f64>,
    /// Each masked-path process already reported, as `AGENT/PID/START`,
    /// with when it was reported, so one process is told once (#2163).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    masked_reported: BTreeMap<String, f64>,
    /// For each agent whose owner requests wait undelivered and were reported, when they were
    /// last reported, so the notice repeats every `owner_stuck` until they are delivered.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owner_stuck_reported: BTreeMap<String, f64>,
    /// For each agent whose owner requests wait undelivered and were reported, the backoff
    /// episode (#840 watch-notice-backoff): the kind of reason, how many notices, when the next
    /// is due, and the last notice's message ID, which a repeat replaces while it is unread.
    /// `owner_stuck_reported` keeps the last notice time for older builds.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owner_stuck_backoff: BTreeMap<String, OwnerStuckEpisode>,
    /// Each probable-misroute quarantine reported, as `AGENT/ID`, with when it was quarantined,
    /// so each is reported once; kept while its filing exists (#2874: no lookback).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    quarantines_reported: BTreeMap<String, f64>,
    /// The sender-notice ledger (#2874 agentctl-send-pending-no-recipient), kept in its own
    /// file, `delivery-notices.json` beside this state, never in this state's JSON: an older
    /// watcher that rewrites the state cannot drop it (it never opens that file).
    #[serde(skip)]
    delivery_notices: DeliveryNotices,
    /// Bridge-down episodes (#3059), in `bridge-alerts.json` beside
    /// this state and never in it, loaded on the first on pass.
    #[serde(skip)]
    bridge_memory: bridge_alerts::BridgeMemory,
    /// Where this state is persisted, when it is: a digest batch is
    /// written there before it is sent (#3014), so a crash between
    /// queueing and the end-of-pass save keeps the batch and its ID.
    /// `None` is a watcher with no state directory, and the in-memory
    /// states tests drive.
    #[serde(skip)]
    state_path: Option<PathBuf>,
    /// Why the digest ledger (#3019 agentctl-digest-ledger) could not be
    /// appended, until an append succeeds. The ledger never blocks a
    /// digest, so this and the log are where a lost row is visible.
    /// Optional and defaulted, so an older reader ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest_ledger_error: Option<String>,
    /// For each agent whose stale queue is held by a refusal that typed nothing and was
    /// escalated (#834), the kind of refusal escalated, so one hold is told once.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    held_reported: BTreeMap<String, String>,
    /// Fingerprint of the agent-teams declaration flag set last notified to
    /// the coordinator (#721), so a standing flag is told once, not per pass.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    team_flags_reported: String,
    /// When the watcher last ran `agent-teams pump` for this host's outbox (#721).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team_pump_at: Option<f64>,
    /// Unsent drafts of ours under the idle sweep (#731
    /// agentctl-paste-tail-flush), by agent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    draft_sweeps: BTreeMap<String, DraftSweep>,
    /// Stuck delivered prompts under the harness-agnostic backstop
    /// (#1560), by agent: persisted so the poll count, press cap and
    /// blocked report survive watcher restarts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    general_backstop: BTreeMap<String, BackstopEntry>,
    /// Permission prompts under the deny sweep (#2421
    /// agentctl-asks-never-block), by agent: which prompt, since when, and
    /// the refusals tried, persisted so the bound and the attempt cap
    /// survive watcher restarts. An older build ignores the field and, if it
    /// writes the state back, drops it, which only restarts the bound.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    permission_denials: BTreeMap<String, DenialEntry>,
    /// Recovery-ladder episodes (phase 2), by agent: persisted so the
    /// bounded escalation survives watcher restarts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ladders: BTreeMap<String, LadderEntry>,
    /// Composer drafts agentctl cannot attribute (#808): left untouched,
    /// tracked so their blocking age can be reported.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unattributed_drafts: BTreeMap<String, DraftSweep>,
    /// Pages sent about open status-file requests (#862 watch-status-requests), by agent and
    /// heading hash; a record goes once its request is answered or edited.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    status_pages: BTreeMap<String, status_requests::PageRecord>,
    /// Status-file pages due and waiting for their recipient's digest
    /// (#3014). A page is recorded in `status_pages` only once its digest
    /// is queued, so an older build that ignores this field still pages it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_status: Vec<PendingStatusPage>,
    /// The digest each open status request last rode in, by request key
    /// (#3014): a repage waits while that copy is still in the queue, so
    /// one live copy per request survives the move into a digest that
    /// must never supersede the other lanes' notices beside it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    status_digests: BTreeMap<String, StatusDigest>,
    /// Pacing reminders already taken into a digest, by their
    /// hour-stable request key (#3131): the drain rewrites an
    /// exhausted budget on every pass, so pending pages alone cannot
    /// keep a sent reminder from returning inside the same hour.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pacing_reminded: BTreeMap<String, f64>,
    /// The live queued tier0 digest per recipient (#3131), with the
    /// entries it rendered, so a pass can withdraw it before a drain
    /// types news its subjects have moved past.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tier0_live: BTreeMap<String, tier0::LiveTier0>,
    /// When the designated coordinator was first seen waiting at a prompt in its own
    /// TUI this episode (#1158 coordinator-never-blocks); cleared when a pass finds
    /// its screen unblocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinator_blocked_since: Option<f64>,
    /// When the fallback or owner was last told about the blocked coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinator_blocked_noticed_at: Option<f64>,
    /// When the owner was last alarmed about one hook confirmation, by agent
    /// and prompt (its reason line) (#1784): one alarm per prompt per window,
    /// so a pane nobody answers does not page the owner every pass.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hook_owner_alarmed: BTreeMap<String, f64>,
    /// When the hourly health sweep last ran (#3100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    health_sweep_at: Option<f64>,
    #[serde(default)]
    health_wakes: BTreeMap<String, f64>,
    /// When a health-sweep coordinator notice last succeeded, by agent
    /// (#3100): a wake retry must never re-send the notice beside it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    health_notices: BTreeMap<String, f64>,
    /// First coordinator finding awaiting its five-minute recheck (#3100).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    health_pending: BTreeMap<String, (String, f64)>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    health_turnovers: BTreeMap<String, f64>,
    /// Turnover owed after a stop whose replacement failed (#3100).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    health_turnover_owed: BTreeMap<String, Value>,
    /// Why no pending notice may be flushed: a full pass stamped
    /// finishes and then couldn't rebuild the control view, so every
    /// recipient on file comes from before those stamps. The guard lives in
    /// the persisted state and is judged in [`flush_notices`] itself,
    /// because the quick check and the rest between passes flush the
    /// same notices minutes later and a guard that only ended the
    /// full pass left them routing by the old tree. A full pass that
    /// rebuilds (or has no registry at all) clears it before it
    /// re-decides a single recipient. Optional and defaulted, so an
    /// older reader ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routing_blocked: Option<String>,
    /// The designated coordinator the last full pass rebuilt its
    /// control view under, for the direct sends that follow the
    /// role rather than the configured sink. Never persisted: a
    /// designation kept across restarts is exactly the stale root
    /// a fresh pass would contradict, and a sweep that runs before
    /// any full pass falls back to the configured name instead.
    #[serde(skip)]
    pass_designated: Option<String>,
    /// Every route the last full pass decided, unobserved lanes
    /// included, since a lane with no episode memory still has a
    /// manager a direct send should reach. Never persisted, for
    /// the designation's reason; the remembered per-agent routes
    /// are what a sweep before any full pass falls back to.
    #[serde(skip)]
    pass_routes: BTreeMap<String, Option<String>>,
}

/// One agent's recovery-ladder episode: when blockage was first seen,
/// failed sweep/redraw cycles, restart times (for the 1/hour cap), and
/// which steps were already notified.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct LadderEntry {
    since: f64,
    /// Consecutive passes that found the pane blocked.
    #[serde(default)]
    passes: u32,
    cycles: u32,
    #[serde(default)]
    restarts: Vec<f64>,
    #[serde(default)]
    notified: Vec<String>,
    /// A step already succeeded this episode: keep the episode (and its
    /// notified list) until the pane is genuinely unblocked, so a pane
    /// that stays blocked never re-notifies or re-acts (#ladder-episode).
    #[serde(default)]
    acted: bool,
    /// Consecutive passes with the pane unblocked.
    #[serde(default)]
    clear_streak: u32,
}

/// Passes genuinely unblocked before a ladder episode closes.
const LADDER_CLEAR_PASSES: u32 = 3;

/// The deterministic recovery ladder (phase 2): for any agent whose pane
/// is blocked (stranded draft, blank/unreadable screen) whatever sender
/// is waiting, escalate sweep -> redraw -> blank check -> bounded
/// child-first restart, one notice per step via `tell_about` (never into
/// the stuck pane, #844). Receipt-persisted in `state.ladders`; total
/// escalation bounded by recovery_ladder's constants.
fn recent_restarts(state: &WatchState, now: f64) -> usize {
    state
        .ladders
        .values()
        .flat_map(|e| e.restarts.iter())
        .filter(|at| now - **at < 3600.0)
        .count()
}

fn run_recovery_ladder(
    _probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    observations: &[Observation],
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    use crate::recovery_ladder::{Ladder, LadderStep};
    let mut rows = Vec::new();
    let no_jams = BTreeSet::new();
    let mut blocked: Vec<String> = Vec::new();
    let mut restarted_this_pass = false;
    for row in observations {
        let Some(screen) = row.screen.as_deref() else {
            continue;
        };
        let blank = crate::submission::is_ansi_blank(screen);
        let drafted = row
            .harness
            .as_deref()
            .and_then(|h| {
                crate::submission::composer_view(h, screen)
                    .and_then(|v| crate::submission::composer_draft(&v))
            })
            .is_some();
        if blank || drafted {
            blocked.push(row.name.clone());
        }
    }
    // (c) An episode ends only after LADDER_CLEAR_PASSES genuinely
    // unblocked passes; until then its notified list survives, so no
    // step is ever notified twice in one episode.
    state.ladders.retain(|agent, entry| {
        if blocked.contains(agent) {
            entry.clear_streak = 0;
            true
        } else {
            entry.clear_streak = entry.clear_streak.saturating_add(1);
            entry.passes = 0;
            entry.clear_streak < LADDER_CLEAR_PASSES
        }
    });
    if options.check_only {
        for agent in &blocked {
            rows.push(json!({"agent": agent, "ladder": "blocked", "due": true}));
        }
        return rows;
    }
    for agent in blocked {
        let host_restarts = recent_restarts(state, now);
        let entry = state
            .ladders
            .entry(agent.clone())
            .or_insert_with(|| LadderEntry {
                since: now,
                passes: 0,
                cycles: 0,
                restarts: Vec::new(),
                notified: Vec::new(),
                acted: false,
                clear_streak: 0,
            });
        // (b) Every consecutive blocked pass counts toward the restart
        // guard; an unblocked pass reset it in the retain above.
        entry.passes = entry.passes.saturating_add(1);
        if entry.acted {
            rows.push(json!({"agent": agent, "ladder": "holding", "detail": "step done; episode kept until the pane is unblocked"}));
            continue;
        }
        let recent = entry
            .restarts
            .iter()
            .filter(|at| now - *at < 3600.0)
            .count() as u32;
        let ladder = Ladder {
            failed_cycles: entry.cycles,
            restarts_last_hour: recent,
            unrecoverable_for: Duration::from_secs_f64((now - entry.since).max(0.0)),
        };
        let step = ladder.next_step();
        // Restart guards: provably stuck across several passes, no visibly
        // running turn/tool, one restart per pass globally, dry-run unless
        // AGENTCTL_LADDER_RESTART=1, and a host-wide cap of 3/hour.
        let screen_text = observations
            .iter()
            .find(|r| r.name == agent)
            .and_then(|r| r.screen.clone())
            .unwrap_or_default();
        let running = screen_text.contains("esc to interrupt") || screen_text.contains("Working");
        let step = if step == LadderStep::Restart
            && (entry.passes < 3 || running || host_restarts >= 3 || restarted_this_pass)
        {
            LadderStep::Redraw
        } else {
            step
        };
        let step_name = format!("{step:?}").to_lowercase();
        if step == LadderStep::Restart
            && std::env::var("AGENTCTL_LADDER_RESTART").as_deref() != Ok("1")
        {
            let pane = _probe.agent_pane(&agent).unwrap_or_else(|| "?".to_owned());
            let why = format!(
                "agent {agent} pane {pane}: blocked for {:.0}s across {} passes with {} failed sweep/redraw cycle(s);                  would TERM the pinned harness child, relaunch in pane {pane} with --resume, and anchor --replace                  in every registry pinning {pane} (AGENTCTL_LADDER_RESTART is not set)",
                (now - entry.since).max(0.0), entry.passes, entry.cycles
            );
            rows.push(
                json!({"agent": agent, "pane": pane, "ladder": "restart", "action": "dry-run",
                             "passes": entry.passes, "cycles": entry.cycles, "detail": why}),
            );
            let _ = tell_about(&routes, notifier, &agent, &no_jams,
                &format!("agentctl watch recovery ladder dry-run: {why}; set AGENTCTL_LADDER_RESTART=1 to enable restarts"),
                &format!("ladder:{agent}:restart:dry-run"), options);
            continue;
        }
        let outcome = match step {
            LadderStep::Sweep => notifier.ladder_sweep(&agent),
            LadderStep::Redraw => notifier.ladder_redraw(&agent),
            LadderStep::Restart => notifier.ladder_restart(&agent),
            LadderStep::OperatorRequired => {
                Err(fail("restart budget exhausted (1/hour); operator required"))
            }
        };
        match outcome {
            Ok(detail) => {
                entry.acted = true;
                if step == LadderStep::Restart {
                    restarted_this_pass = true;
                    entry.restarts.push(now);
                    entry.cycles = 0;
                    entry.since = now;
                }
                rows.push(json!({"agent": agent, "ladder": step_name, "action": "done", "detail": detail}));
            }
            Err(error) => {
                entry.cycles = entry.cycles.saturating_add(1);
                rows.push(json!({"agent": agent, "ladder": step_name, "action": "failed", "detail": error.to_string()}));
            }
        }
        let notice_key = format!("{step_name}:{}", entry.cycles);
        if !entry.notified.contains(&notice_key) {
            entry.notified.push(notice_key);
            let _ = tell_about(
                &routes,
                notifier,
                &agent,
                &no_jams,
                &format!(
                    "agentctl watch recovery ladder: {agent}: step {step_name} (cycle {})",
                    entry.cycles
                ),
                &format!("ladder:{agent}:{step_name}:{}", entry.cycles),
                options,
            );
        }
    }
    rows
}

/// One agent's unsent draft of ours under the idle sweep (#731
/// agentctl-paste-tail-flush): when this exact draft was first seen, how
/// often flushing it failed, and whether the blockage was reported.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct DraftSweep {
    first_seen: f64,
    fingerprint: String,
    failures: u32,
    blocked_reported: bool,
}

/// One agent's stuck delivered prompt under the harness-agnostic backstop
/// (#1560): which prompt, when its match run began, how many consecutive
/// static polls matched, how many Enters were pressed or failed, and
/// whether the cap's BLOCKED notice was sent.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct BackstopEntry {
    prompt_id: String,
    first_matched: f64,
    polls: u32,
    presses: u32,
    failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_press_at: Option<f64>,
    region_hash: u64,
    blocked_reported: bool,
    held_reported: bool,
}

/// An owner (chat-bridge) request waiting undelivered in a registered agent's queue.
#[derive(Clone, Debug)]
pub struct WaitingOwnerPrompt {
    /// The agent whose queue holds it.
    pub agent: String,
    /// Its queue message ID.
    pub id: String,
    /// When it was queued, in Unix seconds.
    pub queued_at: f64,
    /// Why the last attempt left it waiting, as the queue recorded it.
    pub reason: Option<String>,
}

/// A prompt a drain quarantined as a probable misroute: it may have reached another program, so
/// it is never typed again by itself.
#[derive(Clone, Debug)]
pub struct QuarantinedPrompt {
    /// The agent whose queue holds it.
    pub agent: String,
    /// Its queue message ID.
    pub id: String,
    /// When it was quarantined, in Unix seconds.
    pub failed_at: f64,
    /// Its record in the queue's `failed/`.
    pub path: PathBuf,
    /// The first line of its message after any sender header, cut short.
    pub excerpt: String,
    /// The delivery error that quarantined it.
    pub error: String,
    /// Whether it is one of the owner's chat requests.
    pub owner: bool,
    /// Whether its text reached the target pane (`yes` or `no`), with the evidence, as the drain
    /// that filed it recorded (#2875); `None` for a filing made before drains recorded it.
    pub reached_pane: Option<(String, String)>,
}

/// A prompt a drain filed in `failed/` (#2804 agentctl-queue-undeliverable-head-blocks): its text
/// can never be typed, its delivery attempts ran out, or (#2874 agentctl-send-pending-no-recipient)
/// its delivery ended possibly submitted, which is never retried either.
#[derive(Clone, Debug)]
pub struct UndeliveredFiling {
    /// The agent whose queue holds it.
    pub agent: String,
    /// Its queue message ID.
    pub id: String,
    /// When it was filed, in Unix seconds.
    pub failed_at: f64,
    /// Its record in the queue's `failed/`.
    pub path: PathBuf,
    /// The first line of its message after any sender header, shown under the queue's text rule
    /// and cut short.
    pub excerpt: String,
    /// The quarantine error, which opens with its kind.
    pub error: String,
    /// Who sent it, as the record or its sender header says (`unknown` when neither does).
    pub sender: String,
    /// Whether it is one of the owner's chat requests.
    pub owner: bool,
    /// Whether its text reached the target pane (`yes` or `no`), with the evidence, as the drain
    /// that filed it recorded (#2875); `None` for a filing made before drains recorded it.
    pub reached_pane: Option<(String, String)>,
}

/// The sender-facing reach answer (`yes`, `no`, or `unproven`, #2875) and its evidence
/// from a failed record, when the drain recorded a verdict: the three-state
/// `reached_target` when present, else the two-state `reached_pane`.
fn recorded_reach(document: &serde_json::Map<String, Value>) -> Option<(String, String)> {
    let verdict = agent_queue::queue::ReachedTarget::from_document(document)?;
    let evidence = document
        .get("reached_pane_evidence")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some((
        verdict.pane_answer().to_owned(),
        evidence.chars().take(300).collect(),
    ))
}

/// Key prefix, in the watcher state's quarantine map, of an undelivered-filing notice already
/// sent to one recipient (#2804). Such a key is kept for as long as its filing stays in
/// `failed/`, however old: a watcher that was down longer than a lookback still tells.
const UNDELIVERED_KEY: &str = "undelivered:";

/// The senders' delivery-notice ledger (#2874 agentctl-send-pending-no-recipient), persisted as
/// `delivery-notices.json` in the watch state directory, a file older watchers never open.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct DeliveryNotices {
    /// When this watcher first told senders, kept for state compatibility. It no longer
    /// gates anything (#2874): an owed notice is owed however old its filing is, and the
    /// first pass with this build batch-notifies senders of pre-existing filings instead
    /// of skipping them — one notice per filing, batched per sender, ledger-deduped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notices_since: Option<f64>,
    /// Each notice queued, keyed `KIND:AGENT/ID->SENDER`, with when it was queued; a key lasts as
    /// long as the record it is about stays in that state, so each is told once.
    #[serde(default)]
    told: BTreeMap<String, f64>,
}

/// The file name of [`DeliveryNotices`] beside the watch state.
const DELIVERY_NOTICES_FILE: &str = "delivery-notices.json";

/// One prompt a registered sender is told about by [`report_sender_states`] (#2874): still
/// pending past the stale threshold, held untyped because its recipient's generation is unsure,
/// or set aside untyped at the registry's pending bound.
#[derive(Clone, Debug)]
pub struct SenderState {
    /// The agent whose queue holds it.
    pub agent: String,
    /// Its queue message ID.
    pub id: String,
    /// Its record.
    pub path: PathBuf,
    /// Who sent it, as the record or its sender header says.
    pub sender: String,
    /// The first line of its message after any sender header, cut short.
    pub excerpt: String,
    /// When it was queued, in Unix seconds.
    pub queued_at: f64,
    /// What it is now.
    pub kind: SenderStateKind,
}

/// What a [`SenderState`] prompt is now.
#[derive(Clone, Debug, PartialEq)]
pub enum SenderStateKind {
    /// Queued and not typed yet, with the reason its last drain recorded, if any.
    Pending(Option<String>),
    /// Queued and deliberately not typed: the agent's generation is unsure (an incomplete
    /// rename or revive journal reserves its name), named here.
    Held(String),
    /// Set aside untyped at the registry's pending bound, when, and the recorded detail.
    Expired(f64, String),
    /// Set aside because its recipient was archived (or still pending in an archived
    /// queue): no live drain will type it. `ever_typed` distinguishes a prompt an earlier
    /// pass typed (its arrival is for the receipt to decide) from one never typed, whose
    /// resend is safe.
    Stranded {
        /// Whether an earlier pass typed toward the pane.
        ever_typed: bool,
    },
    /// Filed failed, then reclassified delivered on later transcript proof (#2875): the
    /// sender is told it did arrive, once.
    ReclassifiedDelivered,
}

/// One process in a managed session's scope whose working directory is
/// under a masked path (#2163 interim watch guard).
#[derive(Clone, Debug, PartialEq)]
pub struct MaskedProcess {
    /// Managed agent the process is attributed to.
    pub agent: String,
    /// Process ID.
    pub pid: u64,
    /// Process start time (kernel ticks), so a reused PID is a new process.
    pub started: u64,
    /// Working directory under the masked path.
    pub cwd: String,
    /// The masked path the working directory sits under.
    pub masked_path: String,
}

/// Where observations come from; the production source reads the registry through Herdr.
pub trait Probe {
    /// Observe every agent that should be watched this pass. An error means the team
    /// could not be listed at all; the pass reports it and starts no episodes.
    fn observe(&mut self) -> Result<Vec<Observation>>;
    /// Read one lane again, fresh, just before a finished stamp
    /// transaction: its status, screen or event log, transcript and
    /// held input, with no lock held. Work typed at the pane leaves
    /// no queue document, so this read is the only thing that can
    /// catch it between classification and the stamp, and Herdr I/O
    /// doesn't belong under the transaction's lock set. `None` is a
    /// probe that can't re-observe, which leaves the pass
    /// observation standing for episode fixtures; an error is a
    /// read that failed, and the stamp defers rather than stamping
    /// on the classification alone.
    fn reobserve(&mut self, _agent: &str) -> Option<Result<Observation>> {
        None
    }
    /// Whether this pass couldn't tell a down terminal server from a
    /// dead team: every ordinary lane it checked was gone, and the
    /// budget cut at least one unpaused lane it didn't. Episodes
    /// still stand (unreachable is what the pass saw), but no dead
    /// stamp lands on that evidence, because a stamp rewrites a span
    /// and clearing doesn't bring it back. A pass that proved the
    /// server down errors instead, so it never reaches a stamp at
    /// all. The default judges nothing unproved, for probes whose
    /// observations don't come through a terminal server.
    fn terminal_server_unjudged(&mut self) -> bool {
        false
    }
    /// The control view [`Self::observe`] built this pass, designation
    /// included, when this probe has a registry. The default has none,
    /// which is what keeps episode fixtures without a manager working:
    /// they judge episodes and notices, and stamp nothing.
    fn control_facts(&mut self) -> Option<ControlFacts> {
        None
    }
    /// The control view read again, after this pass's finished stamps
    /// and rewrites. Recipients come from this view rather than the
    /// one the observations were made under, so a lane that finished
    /// this pass doesn't take this pass's notices. The default answers
    /// with the stored view, which is right for a probe whose facts
    /// already move with its stamps.
    fn rebuild_control_facts(&mut self) -> Option<Result<ControlFacts>> {
        self.control_facts().map(Ok)
    }
    /// Stamp one proved finish and rehome its recorded reports in the
    /// control layer's transaction, with the number of inputs the
    /// harness itself held. `None` is a probe with no registry to
    /// write to.
    fn stamp_finished(
        &mut self,
        _agent: &str,
        _stamp: &StampRequest,
        _queued_inputs: usize,
        _expected_token: Option<&str>,
        _now: f64,
    ) -> Option<Result<StampOutcome>> {
        None
    }
    /// Clear one lane's finished stamp, judged against the token this
    /// pass read. `None` is a probe with no registry to write to.
    fn clear_finished(
        &mut self,
        _agent: &str,
        _expected_token: Option<&str>,
    ) -> Option<Result<bool>> {
        None
    }
    /// Cloud health rows from the pass's one bounded listing; reporting only.
    fn cloud_health(&mut self, _deadline: Instant) -> Vec<Value> {
        Vec::new()
    }
    /// Every agent name currently registered, when the probe can list its registry.
    /// `None` when that is unknown: persisted watcher state must never be pruned on
    /// a guess. The production probe lists the registry (live records only; the
    /// archive is history, not membership, #1154).
    fn registered_names(&mut self) -> Option<BTreeSet<String>> {
        None
    }
    /// For each registered agent that senders are waiting to deliver to, its name and the
    /// [`crate::lock_wait::contention`] report. The default sees no waits.
    fn delivery_waits(&mut self) -> Vec<(String, Value)> {
        Vec::new()
    }
    /// Every process in a managed session's scope (cgroup or process
    /// tree, MCP servers and build daemons included) whose working
    /// directory is under one of that session's masked paths (#2163).
    /// The default sees none.
    fn masked_processes(&mut self) -> Vec<MaskedProcess> {
        Vec::new()
    }
    /// Drain every interactive agent's queued prompts once (#804), returning one
    /// row per agent that had any (see `ManagedAgents::drain_pending`). The
    /// default drains nothing, for probes that only observe.
    fn drain_queues(
        &mut self,
        _stale: Duration,
        _check_only: bool,
        _now_millis: u64,
        _pacing_state_dir: Option<Arc<Path>>,
    ) -> Vec<Value> {
        Vec::new()
    }
    /// The visible rows of each agent the last [`Self::observe`] read a screen for, by name, for
    /// the quick check between passes. An agent whose rows cannot be read now is left out. The
    /// default reads none.
    fn visible_screens(&mut self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Editor screens for the draft sweep (#731 agentctl-paste-tail-flush):
    /// (agent, screen, harness). The default keeps only names and screens,
    /// which the sweep cannot read a composer from, so it stays out.
    fn editor_screens(&mut self) -> Vec<(String, String, String)> {
        self.visible_screens()
            .into_iter()
            .map(|(agent, screen)| (agent, screen, String::new()))
            .collect()
    }
    /// The queue directory holding one agent's typed-prompt records, which
    /// is what proves an editor draft is agentctl's own.
    fn agent_queue(&self, _agent: &str) -> Option<PathBuf> {
        None
    }
    /// The pane one agent runs in, for ladder reports.
    fn agent_pane(&self, _agent: &str) -> Option<String> {
        None
    }
    /// One agent's permission policy (#2421 agentctl-asks-never-block):
    /// whether a recognised prompt is refused and after how long. The
    /// default is the built-in policy: refuse after 60 s.
    fn permission_policy(&self, _agent: &str) -> crate::profiles::PermissionPolicy {
        crate::profiles::PermissionPolicy::default()
    }
    /// The harness one agent runs, for parsing its editor screen.
    fn agent_harness(&self, _agent: &str) -> Option<String> {
        None
    }
    /// Every owner (chat-bridge) request waiting undelivered in a registered agent's queue. The
    /// default sees none.
    fn waiting_owner_prompts(&mut self) -> Vec<WaitingOwnerPrompt> {
        Vec::new()
    }
    /// The sender of each prompt pending in `agent`'s queue, from its sender header (#834):
    /// `(message id, sender, route)`, such as `("01…", "cl-mq", "agentctl")` or
    /// `("tm-…", "lead@host", "agent-teams")`. The default knows none.
    fn queued_senders(&mut self, _agent: &str) -> Vec<(String, String, String)> {
        Vec::new()
    }
    /// Every prompt quarantined as a probable misroute at or after `since` (Unix seconds). The
    /// default sees none.
    fn quarantined_misroutes(&mut self, _since: f64) -> Vec<QuarantinedPrompt> {
        Vec::new()
    }
    /// Every prompt now in a queue's `failed/` whose quarantine error says it can never be typed
    /// or ran out of delivery attempts (#2804), however long ago it was filed; `None` when the
    /// queues could not be read, so no notice state is pruned on a guess. The default reads
    /// none.
    fn undelivered_filings(&mut self) -> Option<Vec<UndeliveredFiling>> {
        None
    }
    /// Every interactive agent's pending prompts (with any generation hold on the agent) and
    /// the prompts set aside untyped at the registry's pending bound, for the sender notices of
    /// #2874; `None` when the queues could not be read, so no notice state is pruned on a
    /// guess. The default reads none.
    fn sender_states(&mut self) -> Option<Vec<SenderState>> {
        None
    }
    /// Red flags for agent-teams declarations delivering through this
    /// watch's registry (#721), in `agent-teams check` vocabulary. The
    /// default sees none.
    fn team_declaration_flags(&mut self) -> Vec<Value> {
        Vec::new()
    }
    /// The registry's designated coordinator as it stands now, which agent-teams notices go
    /// to (#721): after a handover the watcher's configured coordinator is retired. The default
    /// knows none, so notices go to the configured coordinator.
    fn designated_coordinator(&mut self) -> Option<String> {
        None
    }
    /// Notices agent-teams left on this host when it refused a message as undeliverable, for
    /// teams delivering through this registry (#721), as `(path, notice)`. The default sees
    /// none.
    fn team_undeliverable_notices(&mut self) -> Vec<(PathBuf, Value)> {
        Vec::new()
    }
    /// Stranded coordinator notices filed in this registry's
    /// `.stranded-notices/` collection (#2028): one file per
    /// coordinator archived while designated, each an undelivered
    /// raise until re-sent. The default sees none.
    fn stranded_notice_files(&mut self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// How many messages in this host's agent-teams outbox wait for a retry (#721). The
    /// default sees none.
    fn team_outbox_waiting(&mut self) -> usize {
        0
    }
    /// The registry's status-request configuration and the open requests in the status files
    /// of every live agent not in `skip` (#862 watch-status-requests), or `None` when the
    /// registry has no configuration. One problem names each agent the scan could not prove
    /// (#3042 status-request-state-failures). An error means the configuration cannot be
    /// read or the registry cannot be listed, so no paging state may move. The default has
    /// none.
    fn status_requests(
        &mut self,
        _skip: &BTreeSet<String>,
        _now: f64,
    ) -> std::result::Result<Option<StatusRequests>, String> {
        Ok(None)
    }
    /// The designated coordinator's own latest screen as `(agent, harness, screen)`
    /// (#1158 coordinator-never-blocks): the coordinator is exempt from ordinary
    /// episodes, but its screen is still read so a prompt it is parked on can page
    /// the owner instead of queueing behind itself. The default reads none.
    fn coordinator_screen(&mut self) -> Option<(String, Option<String>, String)> {
        None
    }
    /// The coordinator's full observation for the health sweep (#3100):
    /// transcript and queue as well as screen. It still gets no ordinary
    /// episodes. The default reads none.
    fn coordinator_observation(&mut self) -> Option<Observation> {
        None
    }
    /// Whether this probe can read bridges (#3059). Without one the
    /// report has no `bridge_alerts` field at all.
    fn has_bridge_alert_source(&self) -> bool {
        false
    }
    /// This pass's bridge-alert settings, reread every pass.
    fn bridge_alert_settings(&mut self) -> Option<BridgeAlertSettings> {
        None
    }
    /// Discovery, narrow bridge reads, one registry snapshot, and
    /// the pass roster, as facts. Episodes, route, and sends are
    /// the pass's.
    fn bridge_alert_facts(
        &mut self,
        _request: &BridgeAlertRequest<'_>,
    ) -> Option<BridgeAlertFacts> {
        None
    }
    /// Sleep for `duration` on `clock`, ending early, with `true`, when a status file changes.
    /// The default watches nothing and sleeps it all.
    fn wait_for_status_change(&mut self, clock: &dyn Clock, duration: Duration) -> bool {
        clock.sleep(duration);
        false
    }
}

/// A registry's status-request configuration and the requests open now.
#[derive(Clone, Debug)]
pub struct StatusRequests {
    /// The registry's `status-requests.json`.
    pub config: status_requests::StatusConfig,
    /// The open requests, agents with the oldest first.
    pub open: Vec<status_requests::OpenRequest>,
    /// The agents the scan could not prove, each named once; their
    /// paging, pending and digest state stands.
    pub problems: Vec<status_requests::ScanProblem>,
}

/// Where notices go; the production sink queues one message for the coordinator.
pub trait Notifier {
    /// Durably queue `text` for `coordinator` under `message_id` and return the queue
    /// outcome spelling. An error means nothing was queued and the batch is retried.
    fn notify(&mut self, coordinator: &str, text: &str, message_id: &str) -> Result<String>;
    /// [`Self::notify`] for a notice that must not wait behind the jam it reports: it waits
    /// for the lifecycle lock at watcher rank, below urgent work and above ordinary work
    /// (#2834 agentctl-delivery-lag). Only this route,
    /// [`Self::notify_urgent_identified`], and
    /// [`Self::notify_urgent_expiring`] get that rank; child-done, batch, and
    /// status notices stay ordinary. The default sends it as any other.
    fn notify_urgent(&mut self, coordinator: &str, text: &str, message_id: &str) -> Result<String> {
        self.notify(coordinator, text, message_id)
    }
    /// [`Self::notify_urgent`] naming the exact queue id the copy
    /// stands under (#3059 chat-bridge-down-alert): a copy requeued
    /// past a failed one carries a `-rN` suffix, and a caller that
    /// later withdraws its unread copy must withdraw that id, not
    /// the base one a live requeue would survive. The default
    /// sends urgently and names the asked id.
    fn notify_urgent_identified(
        &mut self,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<(String, String)> {
        Ok((
            self.notify_urgent(coordinator, text, message_id)?,
            message_id.to_owned(),
        ))
    }
    /// [`Self::notify`] for a periodic automated notice (#1157 automated-notice-ttl):
    /// `ttl` (about the notice's own period) bounds how long it may wait untyped before
    /// the queue sets it aside, and `supersede_key` (one per request, lane or check)
    /// makes this copy replace any still-pending copy with the same key, so a blocked
    /// coordinator is not flooded with stale repeats on unblock. The default ignores
    /// both and notifies plainly.
    fn notify_expiring(
        &mut self,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        let _ = (ttl, supersede_key);
        self.notify(coordinator, text, message_id)
    }
    /// [`Self::notify_expiring`] at watcher rank, like [`Self::notify_urgent`].
    fn notify_urgent_expiring(
        &mut self,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        let _ = (ttl, supersede_key);
        self.notify_urgent(coordinator, text, message_id)
    }
    /// Raise one alarm in the owner's chat for a notice no agent can be told (#844
    /// watch-notice-route), under `alarm_id`, and return where it was posted. The default has no
    /// such route.
    fn owner_alarm(&mut self, text: &str, alarm_id: &str) -> Result<String> {
        let _ = (text, alarm_id);
        Err(fail(
            "no owner alarm route: start the watcher with --owner-alarm-bridge DIR",
        ))
    }
    /// Queue one tier0 digest without typing it (#3131); the drain
    /// proves the recipient idle again. The default queues it as an
    /// expiring notice, which is what recording tests observe.
    fn notify_tier0(
        &mut self,
        recipient: &str,
        text: &str,
        message_id: &str,
        owed_since: f64,
        entry_count: usize,
        supersede_key: &str,
    ) -> Result<String> {
        let _ = (owed_since, entry_count);
        self.notify_expiring(recipient, text, message_id, None, Some(supersede_key))
    }
    /// The send-kind forms of the notice methods above. Every watcher
    /// producer names its kind explicitly — digests, tier-0 and direct
    /// safety notices are `watcher-notice`, bridge alerts and the
    /// stranded notice are `bridge-notice` — because a notice that
    /// inherited `ordinary` by silence would count as work and keep a
    /// finished lane unstamped. The defaults drop the kind and call
    /// the plain form, which is what recording tests observe; the
    /// production notifier overrides every one.
    fn notify_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<String> {
        let _ = kind;
        self.notify(coordinator, text, message_id)
    }
    /// [`Self::notify_urgent`] with its send kind named.
    fn notify_urgent_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<String> {
        let _ = kind;
        self.notify_urgent(coordinator, text, message_id)
    }
    /// [`Self::notify_urgent_identified`] with its send kind named.
    fn notify_urgent_identified_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<(String, String)> {
        let _ = kind;
        self.notify_urgent_identified(coordinator, text, message_id)
    }
    /// [`Self::notify_expiring`] with its send kind named.
    #[allow(clippy::too_many_arguments)]
    fn notify_expiring_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        let _ = kind;
        self.notify_expiring(coordinator, text, message_id, ttl, supersede_key)
    }
    /// [`Self::notify_urgent_expiring`] with its send kind named.
    #[allow(clippy::too_many_arguments)]
    fn notify_urgent_expiring_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        let _ = kind;
        self.notify_urgent_expiring(coordinator, text, message_id, ttl, supersede_key)
    }
    /// [`Self::notify_tier0`] with its send kind named.
    #[allow(clippy::too_many_arguments)]
    fn notify_tier0_with_kind(
        &mut self,
        kind: SendKind,
        recipient: &str,
        text: &str,
        message_id: &str,
        owed_since: f64,
        entry_count: usize,
        supersede_key: &str,
    ) -> Result<String> {
        let _ = kind;
        self.notify_tier0(
            recipient,
            text,
            message_id,
            owed_since,
            entry_count,
            supersede_key,
        )
    }
    /// When the recipient last took inbound work, for tier0's quiet
    /// bound. The default proves no recent inbound.
    fn last_inbound(&mut self, recipient: &str) -> Option<f64> {
        let _ = recipient;
        None
    }
    /// Withdraw an earlier notice from `recipient`'s queue so a newer one replaces it (#840
    /// watch-notice-backoff): a copy still waiting there is never typed, and one already
    /// typed is left alone. Returns the queue's outcome. The default cannot withdraw.
    fn withdraw(&mut self, recipient: &str, message_id: &str) -> Result<String> {
        let _ = (recipient, message_id);
        Err(fail("this notifier cannot withdraw notices"))
    }
    /// Whether `message_id`, or a requeue of it, still waits untyped in
    /// `recipient`'s queue (#3014): `Some(true)` pending or in flight,
    /// `Some(false)` proved gone, `None` cannot be proved either way.
    /// Only a proved-waiting copy holds a status repage back, so a stopped
    /// recipient or an unreadable queue never silences a request for good.
    /// The default proves nothing.
    fn notice_waiting(&mut self, recipient: &str, message_id: &str) -> Option<bool> {
        let _ = (recipient, message_id);
        None
    }
    /// Whether `message_id` may be folded into another digest (#3014):
    /// `Some(true)` when every attempt at it is proved absent or filed
    /// failed (the same copies a retry would requeue past),
    /// `Some(false)` when one is pending, in flight, processed, or
    /// cancelled, so its lines were already told or set aside, and
    /// `None` when neither can be proved. Only `Some(true)` lets an
    /// urgent notice claim a failed batch's routine lines, so a batch
    /// that reached the queue is never told twice beside it. The
    /// default proves nothing.
    fn notice_rebatchable(&mut self, recipient: &str, message_id: &str) -> Option<bool> {
        let _ = (recipient, message_id);
        None
    }
    /// Press Enter on a draft agentctl itself typed that sits unsent in
    /// `agent`'s editor, verifying the editor cleared (#731
    /// agentctl-paste-tail-flush). The default cannot act, only report.
    fn flush_draft(&mut self, agent: &str) -> Result<String> {
        let _ = agent;
        Err(fail("this notifier cannot flush editor drafts"))
    }
    /// Press one bare Enter in `agent`'s pane, with no composer reading:
    /// the harness-agnostic backstop's only action (#1560). The caller has
    /// already proved the stuck text is a prompt agentctl delivered. The
    /// default cannot act, only report.
    fn press_enter(&mut self, agent: &str) -> Result<String> {
        let _ = agent;
        Err(fail("this notifier cannot press Enter"))
    }
    /// Answer Muse's plugin-hooks trust dialog in `agent`'s pane per the
    /// registry's policy (#1932): the manager re-reads the pane and
    /// re-verifies the exact dialog before any keypress. `Ok(None)` is
    /// nothing to do — the agent is not at the dialog, or its record is
    /// gone (archived since the pass read it, #2222) — and is silent.
    /// The default cannot act, only report.
    fn answer_hooks_trust(&mut self, agent: &str) -> Result<Option<String>> {
        let _ = agent;
        Err(fail("this watcher cannot answer hooks dialogs"))
    }
    /// Refuse the permission prompt `agent`'s pane shows (#2421
    /// agentctl-asks-never-block), only if it is still `expected`: the
    /// manager re-reads the pane and re-recognises the prompt before every
    /// key and only ever selects its refusing option. `Ok(None)` is nothing
    /// to refuse any more, and silent. The default cannot act, only report.
    fn deny_permission_prompt(
        &mut self,
        agent: &str,
        expected: &crate::harness_tui::Denial,
    ) -> Result<Option<String>> {
        let _ = (agent, expected);
        Err(fail("this watcher cannot answer permission prompts"))
    }
    /// Recovery ladder step 1: submit a stranded draft of ours (bare Enter).
    fn ladder_sweep(&mut self, agent: &str) -> Result<String> {
        self.flush_draft(agent)
    }
    /// Recovery ladder step 2: force the TUI to redraw and re-read it.
    fn ladder_redraw(&mut self, agent: &str) -> Result<String> {
        let _ = agent;
        Err(fail("this notifier cannot redraw panes"))
    }
    /// Recovery ladder step 4: child-first restart with --resume.
    fn ladder_restart(&mut self, agent: &str) -> Result<String> {
        let _ = agent;
        Err(fail("this notifier cannot restart agents"))
    }
    /// Refresh an observed session within a positively pinned native process lifetime.
    fn follow_observed_session(&mut self, _agent: &str) -> Result<bool> {
        Ok(false)
    }
    /// Retry a verified transient failure, under the recipient's lifecycle/input guards.
    /// The continue prompt itself is queued by the control layer,
    /// which is where its `recovery-continue` send kind belongs; the
    /// watcher's own notice about the attempt is a watcher notice.
    fn recover_transient(
        &mut self,
        _agent: &str,
        _cause: crate::stuck::StuckCause,
    ) -> Result<String> {
        Err(fail("this watcher cannot recover transient failures"))
    }
    /// Interrupt `agent`'s running turn and deliver the input queued for it, in its harness or
    /// in agentctl's queue (the auto-interrupt policy), but only while its screen still shows a
    /// running turn whose [`crate::turn_state::quiet_rows`] hash to `expected`: a turn that moved
    /// since the pass looked is left alone. An error means nothing was pressed. The default
    /// cannot.
    fn interrupt_and_deliver(&mut self, agent: &str, _expected: u64) -> Result<Interrupt> {
        Err(fail(format!("this watcher cannot interrupt {agent}")))
    }
    /// Set aside an agent-teams undeliverable notice the coordinator has been told about, so it
    /// is told once (#721). The default does nothing.
    fn acknowledge_team_notice(&mut self, _path: &Path) -> std::result::Result<(), String> {
        Ok(())
    }
    /// Turn over a rechecked-dead coordinator (#3100). The default cannot.
    fn turnover_coordinator(
        &mut self,
        _agent: &str,
        _profile: &str,
        _row: &Value,
    ) -> Result<Value> {
        Err(fail("this watcher cannot turn over a coordinator"))
    }
    /// Start `agent-teams pump --deferred` for this host's outbox without waiting for it, and
    /// say what was started (#721). The default cannot.
    fn run_team_pump(&mut self) -> std::result::Result<String, String> {
        Err("this watcher cannot run agent-teams pump".to_owned())
    }
}

/// What an auto-interrupt did.
#[derive(Clone, Debug)]
pub struct Interrupt {
    /// Whether Escape was pressed.
    pub pressed: bool,
    /// One line saying what happened.
    pub detail: String,
}

/// The watcher's clock, injectable for tests.
pub trait Clock {
    /// Seconds since the Unix epoch.
    fn now(&self) -> f64;
    /// Pause between passes; it ends early once [`Clock::terminated`] does.
    fn sleep(&self, duration: Duration);
    /// Whether the watcher was asked to stop (#870 agentctl-service-slow-stop): it saves its
    /// state and returns at the next pass boundary or sleep.
    fn terminated(&self) -> bool {
        false
    }
}

/// The real clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }

    fn sleep(&self, duration: Duration) {
        crate::agent::sleep_unless_terminated(duration);
    }

    fn terminated(&self) -> bool {
        crate::agent::termination_requested()
    }
}

/// Rows near the bottom of the screen searched for a retry banner.
const RETRY_WINDOW_LINES: usize = 15;

/// Why an agent seems to go round in circles, from its screen: a retry banner near the bottom
/// (`Retrying in 5 seconds… (attempt 3/10)`), the same tool command as its last `repeats` actions
/// (Codex `• Ran CMD`, Claude Code `● Tool(ARGS)`), or one error line in `repeats` different
/// action blocks (one compiler run that prints the same error for several places is one block).
fn repeated_activity(screen: &str, repeats: usize) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.len().saturating_sub(RETRY_WINDOW_LINES);
    for line in &lines[start..] {
        let lowered = line.to_ascii_lowercase();
        let attempt = lowered.split("attempt ").skip(1).any(|rest| {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && rest[digits..].starts_with('/')
        });
        // Harness banners only: Claude Code's `API Error ... Retrying in 8 seconds… (attempt
        // 4/10)` and Codex's `■`/`⚠` status rows; a tool printing "reconnecting" is not one.
        let harness_row = line.trim_start().starts_with(['■', '⚠']);
        if (lowered.contains("retrying in") && (attempt || lowered.contains("error")))
            || (harness_row && (lowered.contains("retrying") || lowered.contains("reconnecting")))
        {
            return Some(format!(
                "retry banner: {}",
                line.trim()
                    .chars()
                    .take(QUOTED_LINE_CHARS)
                    .collect::<String>()
            ));
        }
    }
    if repeats < 2 {
        return None;
    }
    let mut actions: Vec<String> = Vec::new();
    let mut errors: BTreeMap<String, std::collections::BTreeSet<usize>> = BTreeMap::new();
    for line in &lines {
        // Every action row counts, so a test run, an edit and the same test again is not a
        // loop: Codex's `• Ran`, `• Edited`, `• Explored` ..., Claude Code's `● Tool(ARGS)`.
        let action = line
            .strip_prefix("• ")
            .filter(|rest| {
                rest.split_whitespace().next().is_some_and(|verb| {
                    matches!(
                        verb,
                        "Ran"
                            | "Edited"
                            | "Explored"
                            | "Read"
                            | "Updated"
                            | "Added"
                            | "Deleted"
                            | "Searched"
                            | "Called"
                            | "Wrote"
                            | "Applied"
                    )
                })
            })
            .or_else(|| {
                line.strip_prefix("● ")
                    .filter(|rest| rest.contains('(') && rest.trim_end().ends_with(')'))
            });
        if let Some(action) = action {
            let action = action.strip_prefix("Ran ").unwrap_or(action);
            actions.push(action.trim().chars().take(QUOTED_LINE_CHARS).collect());
            continue;
        }
        let text = line
            .trim_start()
            .trim_start_matches(['└', '⎿', '│', ' '])
            .trim_end();
        if ["Error:", "error:", "ERROR:", "error["]
            .iter()
            .any(|prefix| text.starts_with(prefix))
        {
            errors
                .entry(text.chars().take(QUOTED_LINE_CHARS).collect())
                .or_default()
                .insert(actions.len());
        }
    }
    if actions.len() >= repeats {
        let tail = &actions[actions.len() - repeats..];
        if tail.iter().all(|action| *action == tail[0]) {
            return Some(format!(
                "the same command ran {repeats} times in a row: {}",
                tail[0]
            ));
        }
    }
    errors
        .into_iter()
        .filter(|(_, blocks)| blocks.len() >= repeats)
        .max_by_key(|(_, blocks)| blocks.len())
        .map(|(error, blocks)| format!("the same error in {} attempts: {error}", blocks.len()))
}

/// How long ago, as a notice phrase.
fn ago(now: f64, since: f64) -> String {
    crate::turn_state::format_age(now - since)
}

/// A gate step past the p95 of its recorded history, the furthest past it first.
fn over_expected(
    observation: &Observation,
    options: &WatchAgentsOptions,
    memory: &AgentMemory,
    now: f64,
) -> Option<Finding> {
    let work = observation.work.as_ref()?;
    work.steps()
        .filter(|step| step.root.is_some())
        .filter_map(|step| {
            let name = step.step.as_deref()?;
            let started = step.started_at?;
            let (p95, runs) = options.step_history.p95(name)?;
            let age = now - started;
            (age > p95 && p95 > 0.0).then_some((age / p95, step, name, started, p95, runs))
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, step, name, started, p95, runs)| {
            let blocked = memory
                .work
                .get(&step.key)
                .filter(|mark| now - mark.changed_at >= options.stall.as_secs_f64())
                .and(step.waits_on.as_deref())
                .map_or_else(String::new, |why| format!("; no CPU or I/O for a while: {why}"));
            Finding::timed(
                EpisodeKind::OverExpected,
                format!(
                    "gate step {name} running {}, past its p95 of {} over {runs} recorded runs{blocked}",
                    ago(now, started),
                    crate::turn_state::format_age(p95)
                ),
                started,
                Some(p95),
            )
        })
}

/// The tool or gate step that has used no CPU and moved no bytes the longest, past the stall
/// threshold, with what the kernel says it waits on. A gate step is judged on its own, so one
/// step stuck behind a lock is reported while its siblings run; a tool command only when every
/// tool is still and the screen has not moved either.
fn blocked_work(
    observation: &Observation,
    options: &WatchAgentsOptions,
    memory: &AgentMemory,
    now: f64,
) -> Option<Finding> {
    let work = observation.work.as_ref()?;
    let stall = options.stall.as_secs_f64();
    let still_since = |key: &str| memory.work.get(key).map_or(now, |mark| mark.changed_at);
    if let Some((step, since)) = work
        .steps()
        .filter(|step| step.waits_on.is_some() && step.root.is_some())
        .map(|step| (step, still_since(&step.key)))
        .filter(|(_, since)| now - since >= stall)
        .min_by(|left, right| left.1.total_cmp(&right.1))
    {
        return Some(Finding::timed(
            EpisodeKind::ToolBlocked,
            format!(
                "gate step {} blocked {}: {}",
                step.step.as_deref().unwrap_or("?"),
                ago(now, since),
                step.waits_on.as_deref().unwrap_or("no CPU or I/O")
            ),
            since,
            None,
        ));
    }
    let tools: Vec<_> = work.tools().collect();
    if tools.is_empty() {
        return None;
    }
    let since = tools
        .iter()
        .map(|tool| still_since(&tool.key))
        .fold(memory.screen_changed_at, f64::max);
    if now - since < stall {
        return None;
    }
    // The most specific explanation: a cause other than waiting for a child, if any tool has one.
    let tool = tools
        .iter()
        .find(|tool| {
            tool.waits_on
                .as_deref()
                .is_some_and(|why| !why.ends_with("waits for a child process"))
        })
        .or_else(|| tools.first())
        .expect("tools is not empty");
    Some(Finding::timed(
        EpisodeKind::ToolBlocked,
        format!(
            "tool blocked {}: {}",
            ago(now, since),
            tool.waits_on
                .clone()
                .unwrap_or_else(|| format!("`{}` uses no CPU and moves no bytes", tool.command))
        ),
        since,
        None,
    ))
}

/// The condition one observation shows, with the line or error that proves it. `memory` is
/// already updated with this pass's screen, work counters and progress metric.
/// Screen changes are handled by the caller: a changed screen ends a stall episode.
/// Whether `observation`'s agent is standing: its record says so, or `--standing` names it.
fn is_standing(observation: &Observation, options: &WatchAgentsOptions) -> bool {
    observation.standing || options.standing.contains(&observation.name)
}

/// An idle agent whose last turn ended on a model-provider error its transcript records
/// (#2523): the harness gave up on the turn, and nothing on screen need say so any more (the
/// error row scrolled away, or no retry banner was drawn). An error still on screen was already
/// raised as its `Stuck` cause by `blocked_finding`; this is the case the screen no longer shows,
/// so it is `ApiError`, which transient recovery (it re-reads the error on screen before it
/// types anything) never acts on. The episode starts when the error was recorded.
fn turn_error_finding(observation: &Observation, now: f64) -> Option<Finding> {
    if !matches!(observation.status.as_str(), "idle" | "done") {
        return None;
    }
    let error = observation.transcript.as_ref()?.turn_error.as_ref()?;
    let named = [
        error.status.map(|status| status.to_string()),
        error.kind.clone(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let what = if named.is_empty() {
        "API error".to_owned()
    } else {
        format!("API error ({named})")
    };
    let age = crate::turn_state::format_age((now - error.at).max(0.0));
    let mut detail = format!("{what} ended the turn {age} ago; idle since");
    if !error.detail.is_empty() {
        detail.push_str(": ");
        detail.push_str(&error.detail);
    }
    Some(Finding::timed(
        EpisodeKind::ApiError,
        detail,
        error.at,
        None,
    ))
}

fn classify(
    observation: &Observation,
    options: &WatchAgentsOptions,
    memory: &AgentMemory,
    now: f64,
) -> Option<Finding> {
    if observation.status == "gone" {
        return Some(Finding::new(EpisodeKind::Dead, observation.detail.clone()));
    }
    if let Some(view) = &observation.headless {
        if view.unreadable.is_some() {
            return None;
        }
        return classify_headless(observation, view, options, memory, now);
    }
    let screen = observation.screen.as_deref()?;
    if let Some((kind, detail)) = blocked_finding(screen, observation.harness.as_deref()) {
        return Some(Finding::new(kind, detail));
    }
    if let Some(finding) = turn_error_finding(observation, now) {
        return Some(finding);
    }
    if observation
        .harness
        .as_deref()
        .is_some_and(crate::unknown_harness::is_unknown)
    {
        return classify_generic(observation, options, memory, now, screen);
    }
    let turn = crate::turn_state::read_screen(screen);
    // A turn past --turn-minutes with input queued behind it: a harness that submits queued
    // input only when the turn ends will not read it until then.
    let working_for = memory.working_since.map(|since| now - since);
    if let Some(age) = crate::turn_state::turn_age(&turn, working_for) {
        let queued = turn.queued > 0 || observation.backlog.waiting > 0;
        if turn.running && queued && age >= options.turn.as_secs_f64() {
            let detail = crate::turn_state::summary(&turn, &observation.backlog, Some(age))
                .unwrap_or_else(|| {
                    format!("inside one turn for {}", crate::turn_state::format_age(age))
                });
            return Some(Finding::timed(
                EpisodeKind::TurnQueued,
                detail,
                now - age,
                Some(options.turn.as_secs_f64()),
            ));
        }
    }
    if matches!(observation.status.as_str(), "idle" | "done") && observation.has_delivered {
        // Anything pending used to suppress this whole block, so a
        // lane holding one old digest never produced the verdict
        // the finished transaction exists to judge by send kind.
        // The verdict is read whatever waits; every other finding
        // below keeps the old rule, because idle with work queued is
        // still the delivery path's business, not a missing verdict.
        let running = turn_running(screen);
        // The narrow reads can only turn Some into None (#1942), so they
        // are used only with a process sample that has no tools and (for
        // Claude) a shell count: a missing sample means maybe a tool, a
        // live tool means the wide read decides, and sub-agents run
        // inside the harness where the tree never shows them. A
        // progressing tool then never reads as idle (guard below).
        let wide = crate::harness::claude::background_work_wide(screen);
        let narrow_claude = match (&wide, observation.work.as_ref()) {
            (Some(what), Some(sample))
                if sample.tools().next().is_none() && what.contains("shell") =>
            {
                background_work(screen)
            }
            _ => wide.clone(),
        };
        let sample_quiet = observation
            .work
            .as_ref()
            .is_some_and(|sample| sample.tools().next().is_none());
        // Shells stay apart from the whole count (#2838
        // agentctl-model-failure-idle): a watching Muse monitor or a
        // live sub-agent runs inside the harness and leaves no shell in
        // its tree, so it holds the lane to the stall rule below
        // without ever being accused as a phantom shell. Only counted
        // shells take the process-tree check, and an unrecognised panel
        // row counts as nothing here.
        let (background, counted_shells) = match narrow_claude {
            Some(what) => {
                let shells = what.contains("shell").then(|| what.clone());
                (Some(what), shells)
            }
            None => {
                let items = if sample_quiet {
                    crate::harness::muse::background_items(screen)
                } else {
                    crate::harness::muse::background_items_wide(screen)
                };
                let shells: Vec<_> = items
                    .iter()
                    .filter(|item| item.kind == crate::harness::muse::BackgroundKind::Shell)
                    .cloned()
                    .collect();
                (
                    crate::harness::muse::background_summary(&items),
                    crate::harness::muse::background_summary(&shells),
                )
            }
        };
        let work = background.or_else(|| running.then(|| "esc to interrupt".to_owned()));
        // A running turn means a verdict on screen is not this turn's last word yet, so only
        // the stall rule applies. Background shells or agents left running do not: a child
        // that said it is done is done.
        if !running {
            if let Some(verdict) = verdict_line(screen, &options.markers) {
                return Some(Finding::new(EpisodeKind::ChildDone, verdict));
            }
        }
        if observation.has_pending {
            return None;
        }
        if let (Some(sample), Some(what), false) =
            (observation.work.as_ref(), &counted_shells, running)
        {
            // The agent waits on its background shells: gone is reported at the idle
            // threshold, idle ones at the stall threshold, and running ones not at all.
            let since = memory.screen_changed_at.max(memory.work_changed_at);
            if sample.tools().next().is_none() {
                // Before calling the counted shell phantom, look past
                // the harness's process tree (#2225, #3048): a
                // background child re-parented out of it (double fork,
                // setsid) still sits in a non-root cgroup a process in
                // the tree names, exact or a descendant, or in the
                // harness's session. Live scoped processes are counted
                // and the first few named, so an operator can check
                // before acting, however many lanes a shared cgroup
                // holds. This is checked first: live evidence stands
                // even when another part of the scope is unverified.
                if !sample.scoped_live.is_empty() {
                    let pids = sample
                        .scoped_live
                        .iter()
                        .take(SCOPED_PIDS_LISTED)
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let more = sample.scoped_live.len().saturating_sub(SCOPED_PIDS_LISTED);
                    let more = if more > 0 {
                        format!(", and {more} more")
                    } else {
                        String::new()
                    };
                    return Some(Finding::timed(
                        EpisodeKind::BackgroundWait,
                        format!(
                            "status {} waiting on background work the screen counts ({what}); no shell runs under its harness, but {} live process(es) in a scope its tree names outside its tree (PID {pids}{more}) still run, so the counted work is not called phantom",
                            observation.status,
                            sample.scoped_live.len()
                        ),
                        since,
                        Some(options.stall.as_secs_f64()),
                    ));
                }
                // A root or unreadable cgroup in the tree cannot prove
                // the scope empty (#2225, #3048): the count is
                // unverified, and no restart is ever suggested from an
                // unverified check.
                if sample.scope_unverified || sample.cgroup_unreadable {
                    let why = if sample.cgroup_unreadable {
                        "its harness cgroup could not be read"
                    } else {
                        "its harness or a process still in its tree is in the root cgroup or has no readable cgroup"
                    };
                    return Some(Finding::timed(
                        EpisodeKind::BackgroundWait,
                        format!(
                            "status {} waiting on background work the screen counts ({what}), but {why}, so the count is unverified and no shell can be called phantom; no restart is suggested from an unverified check",
                            observation.status
                        ),
                        since,
                        Some(options.idle.as_secs_f64()),
                    ));
                }
                return Some(Finding::timed(
                    EpisodeKind::BackgroundWait,
                    format!(
                        "status {} waiting on background work the screen counts ({what}), but no shell runs under its harness; if {} confirms the entry is stale, clear it with `agentctl restart {} --when-idle` (add --stop-background-tasks only after that confirmation); nothing is cleared automatically (#2045 agentctl-muse-phantom-background-send)",
                        observation.status, observation.name, observation.name
                    ),
                    since,
                    Some(options.idle.as_secs_f64()),
                ));
            }
            return blocked_work(observation, options, memory, now).map(|finding| Finding {
                kind: EpisodeKind::BackgroundWait,
                detail: format!(
                    "status {} waiting on background work ({what}) that is idle: {}",
                    observation.status, finding.detail
                ),
                ..finding
            });
        }
        // A running turn or its own background work is not idle, whatever Herdr's
        // status says: the stall rule still reports it if the screen stops changing.
        if let Some(what) = work {
            if running && observation.work.is_some() {
                return working_finding(observation, options, memory, now, screen, &turn);
            }
            return Some(Finding::new(
                EpisodeKind::Stalled,
                format!(
                    "status {} while the screen shows work running ({what}); screen unchanged",
                    observation.status
                ),
            ));
        }
        // Never idle while a tool under the harness is progressing (#1942):
        // its CPU or I/O moved inside the stall window, so this pass is
        // quiet rather than a verdict that the agent stopped.
        if let Some(sample) = observation.work.as_ref() {
            let stall = options.stall.as_secs_f64();
            let progressing = sample.tools().any(|tool| {
                memory
                    .work
                    .get(&tool.key)
                    .is_some_and(|mark| now - mark.changed_at < stall)
            });
            if progressing {
                return None;
            }
        }
        return Some(Finding::new(
            EpisodeKind::IdleNoVerdict,
            format!("status {} with no verdict marker", observation.status),
        ));
    }
    if observation.status == "working" {
        return working_finding(observation, options, memory, now, screen, &turn);
    }
    None
}

/// What is wrong with an agent whose harness no adapter reads (`--harness unknown`), judged from
/// its screen alone: no Herdr status, turn marker or transcript. A menu or dialog at the bottom is
/// an approval episode. Once it was delivered a prompt, a screen that stood
/// still since the last pass is idle, timed from its last change: a finish with a `DONE:` or
/// `BLOCKED:` line whatever its queue holds, else idle without a verdict when nothing waits.
/// A screen that keeps changing is working. The episode and its notice stand as they always
/// did; only the finished stamp asks for more proof than an echoed marker.
fn classify_generic(
    observation: &Observation,
    options: &WatchAgentsOptions,
    memory: &AgentMemory,
    now: f64,
    screen: &str,
) -> Option<Finding> {
    if let Some(line) = crate::screen_heuristics::menu_open(screen, None) {
        return Some(Finding::new(
            EpisodeKind::ApprovalPrompt,
            line.chars().take(QUOTED_LINE_CHARS).collect::<String>(),
        ));
    }
    let still = now - memory.screen_changed_at >= crate::unknown_harness::QUIET.as_secs_f64();
    if !observation.has_delivered || !still {
        return None;
    }
    if let Some(verdict) = verdict_line(screen, &options.markers) {
        return Some(Finding::new(EpisodeKind::ChildDone, verdict));
    }
    if observation.has_pending {
        return None;
    }
    Some(Finding::timed(
        EpisodeKind::IdleNoVerdict,
        "screen unchanged with no verdict marker (unknown harness)",
        memory.screen_changed_at,
        None,
    ))
}

/// What is wrong with a headless agent, judged from its event log and queue instead of a screen
/// (`#589 headless-watch`, design 7.2). Inside a turn: input queued behind a turn past
/// `--turn-minutes` is `turn-queued`, and a log that has not moved is `stalled`, timed from its
/// last event. Idle: input left queued is `stalled` (the wrapper delivers at once, so this is
/// due after the dead threshold), a verdict in the last turn's prose is `child-done`, and none
/// is `idle-no-verdict`, timed from the turn's end. A permission prompt the wrapper holds for
/// the owner (`#671 headless-approval-surface`) is an approval episode, timed from its
/// `approval.requested`; under `--permission-prompts none` nothing waits at a prompt.
fn classify_headless(
    observation: &Observation,
    view: &crate::headless::watch::View,
    options: &WatchAgentsOptions,
    memory: &AgentMemory,
    now: f64,
) -> Option<Finding> {
    let age = |since: f64| crate::turn_state::format_age((now - since).max(0.0));
    match observation.status.as_str() {
        "working" => {
            if let Some((id, tool, summary, asked)) = &view.pending_approval {
                return Some(Finding::timed(
                    EpisodeKind::ApprovalPrompt,
                    format!(
                        "waiting {} for the owner to answer approval {id}: {tool} {summary} (agentctl approve|deny {} {id}, or approve/deny in chat)",
                        age(*asked),
                        observation.name
                    ),
                    *asked,
                    None,
                ));
            }
            let since = view.busy_since.or(memory.working_since).unwrap_or(now);
            let backlog = &observation.backlog;
            if backlog.waiting > 0 && now - since >= options.turn.as_secs_f64() {
                return Some(Finding::timed(
                    EpisodeKind::TurnQueued,
                    format!(
                        "turn {} running for {} with {} input(s) queued behind it, the oldest for {}{}",
                        view.turn,
                        age(since),
                        backlog.waiting,
                        backlog.oldest_waiting_seconds.map_or_else(|| "unknown".to_owned(), crate::turn_state::format_age),
                        backlog.incomplete_suffix(),
                    ),
                    since,
                    Some(options.turn.as_secs_f64()),
                ));
            }
            let quiet = view.last_event_at.unwrap_or(now);
            let tool = view
                .open_tool
                .as_ref()
                .map_or_else(String::new, |(tool, summary, at)| {
                    format!("; {tool} running for {}: {summary}", age(*at))
                });
            Some(Finding::timed(
                EpisodeKind::Stalled,
                format!(
                    "event log silent for {} in turn {} (running for {}){tool}",
                    age(quiet),
                    view.turn,
                    age(since)
                ),
                quiet,
                None,
            ))
        }
        "taken-over" => {
            // Only a takeover whose interactive session is over is observed (see `check`):
            // nothing runs the agent's queue until `handback`.
            let since = view.last_event_at.unwrap_or(now);
            Some(Finding::timed(
                EpisodeKind::Stalled,
                format!(
                    "interactive takeover over for {} with {} input(s) queued{}; run agentctl handback {} to resume it headless",
                    age(since),
                    observation.backlog.waiting,
                    observation.backlog.incomplete_suffix(),
                    observation.name
                ),
                since,
                Some(options.idle.as_secs_f64()),
            ))
        }
        "idle" => {
            let backlog = &observation.backlog;
            // A verdict in the last turn's prose is the finish,
            // whatever waits in the queue: the finished transaction
            // reads the queue by send kind and cancels it only for
            // work that still counts, and `update_undelivered`
            // raises the queue itself as a side episode, so the
            // verdict doesn't swallow the stalled alarm. A typed
            // failure keeps its
            // precedence, so the stalled-queue finding below still
            // covers a failed turn with input waiting.
            if backlog.deliverable > 0 && observation.has_delivered && view.last_error.is_none() {
                if let Some(verdict) = crate::headless::watch::verdict(view, &options.markers) {
                    return Some(Finding::new(
                        EpisodeKind::ChildDone,
                        format!("turn {}: {verdict}", view.turn),
                    ));
                }
            }
            if backlog.deliverable > 0 {
                let since = now - backlog.oldest_waiting_seconds.unwrap_or(0.0);
                return Some(Finding::timed(
                    EpisodeKind::Stalled,
                    format!(
                        "idle with {} input(s) queued for {}; the wrapper has not delivered them{}",
                        backlog.deliverable,
                        age(since),
                        backlog.incomplete_suffix()
                    ),
                    since,
                    Some(options.dead.as_secs_f64()),
                ));
            }
            if !observation.has_delivered {
                return None;
            }
            // #3091: a turn the harness failed, typed, is an
            // `api-error` episode naming its class — never an idle
            // lane that merely "ended error", and never a verdict
            // an earlier message happened to carry. No transient
            // recovery acts on it: that path re-reads a pane, and a
            // headless lane has none.
            if let Some(error) = &view.last_error {
                // Provider text is not ours (#3091 review): the tail
                // already bounds and makes it inert, and an episode
                // detail reaches a notice and a terminal too.
                let inert = |text: &str, bytes: usize| {
                    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    crate::headless::events::excerpt(
                        &crate::headless::render::sanitize(&flat),
                        bytes,
                    )
                };
                let class = inert(error["class"].as_str().unwrap_or("failed"), 64);
                let status = error["http_status"]
                    .as_u64()
                    .map_or_else(String::new, |status| format!(" HTTP {status}"));
                let retryable = match error["retryable"].as_bool() {
                    Some(true) => ", retryable",
                    Some(false) => ", not retryable",
                    None => "",
                };
                let message = inert(error["message"].as_str().unwrap_or_default(), 400);
                let ended = view.turn_completed_at.unwrap_or(now);
                let mut detail = format!(
                    "turn {} failed ({class}{status}{retryable}) {} ago; idle since",
                    view.turn,
                    age(ended)
                );
                if !message.is_empty() {
                    detail.push_str(": ");
                    detail.push_str(&message);
                }
                return Some(Finding::timed(EpisodeKind::ApiError, detail, ended, None));
            }
            if let Some(verdict) = crate::headless::watch::verdict(view, &options.markers) {
                return Some(Finding::new(
                    EpisodeKind::ChildDone,
                    format!("turn {}: {verdict}", view.turn),
                ));
            }
            // No completion in the window is no clock (#2995): the episode
            // keeps its first-seen time, never a fresh `now` every pass.
            let detail = match view.turn_completed_at {
                Some(ended) => format!(
                    "idle for {} since turn {} ended {}",
                    age(ended),
                    view.turn,
                    view.last_outcome
                        .as_deref()
                        .unwrap_or("(not in the recent log)")
                ),
                None => format!(
                    "idle since turn {} ended (completion time not in the recent log)",
                    view.turn
                ),
            };
            Some(match view.turn_completed_at {
                Some(ended) => Finding::timed(EpisodeKind::IdleNoVerdict, detail, ended, None),
                None => Finding::new(EpisodeKind::IdleNoVerdict, detail),
            })
        }
        _ => None,
    }
}

/// What is wrong with an agent that is inside a turn, if anything: a loop, a gate step past its
/// p95, a progress metric that stands still, a blocked tool, or a silent stream. Without a
/// `/proc` sample only the screen rule applies: unchanged screen, stalled.
fn working_finding(
    observation: &Observation,
    options: &WatchAgentsOptions,
    memory: &AgentMemory,
    now: f64,
    screen: &str,
    turn: &crate::turn_state::ScreenTurn,
) -> Option<Finding> {
    if let Some(detail) = repeated_activity(screen, options.loop_repeats) {
        return Some(Finding::new(EpisodeKind::Looping, detail));
    }
    if let Some(finding) = over_expected(observation, options, memory, now) {
        return Some(finding);
    }
    if let Some(reading) = observation.progress.as_ref() {
        let since = memory.progress_changed_at;
        if now - since >= reading.window_seconds {
            let value = reading.quoted();
            let mut detail = format!(
                "no progress for {}: {} unchanged while it works",
                ago(now, since),
                reading.source
            );
            if !value.is_empty() {
                detail.push_str(&format!(" (\"{value}\")"));
            }
            if let Some(error) = &reading.error {
                detail.push_str(&format!("; last read failed: {error}"));
            }
            return Some(Finding::timed(
                EpisodeKind::NoProgress,
                detail,
                since,
                Some(reading.window_seconds),
            ));
        }
    }
    let Some(work) = observation.work.as_ref() else {
        return Some(Finding::new(EpisodeKind::Stalled, "screen unchanged"));
    };
    let activity = observation.transcript.as_ref();
    if let Some(mut finding) = blocked_work(observation, options, memory, now) {
        if let Some(tool) = activity.and_then(|activity| activity.tool.as_ref()) {
            finding.detail.push_str(&format!(
                "; the transcript shows {} called {} ago, {}",
                tool.describe(),
                ago(now, tool.started_at),
                tool.describe_limit()
            ));
        }
        return Some(finding);
    }
    // A call that set no timeout, and that its harness does not bound, is reported once it has
    // run past --untimed-tool-minutes, working or not: nothing will stop it.
    if let Some(tool) = activity.and_then(|activity| activity.tool.as_ref()) {
        if tool.untimed() && now - tool.started_at >= options.untimed_tool.as_secs_f64() {
            let state = if work.items.is_empty() {
                "no process under the harness"
            } else if now - memory.work_changed_at >= options.stall.as_secs_f64() {
                "its processes use no CPU and move no bytes"
            } else {
                "its processes are working"
            };
            return Some(Finding::timed(
                EpisodeKind::UntimedTool,
                format!(
                    "tool call running {} with no timeout: {}; {state}",
                    ago(now, tool.started_at),
                    tool.describe()
                ),
                tool.started_at,
                Some(options.untimed_tool.as_secs_f64()),
            ));
        }
    }
    if work.items.is_empty() {
        let since = memory.screen_changed_at.max(memory.work_changed_at).max(
            activity
                .and_then(|activity| activity.last_progress_at)
                .unwrap_or(0.0),
        );
        if now - since >= options.stall.as_secs_f64() {
            // The transcript can name a call no process runs for: an MCP tool, a web fetch, a
            // sub-agent inside the harness.
            if let Some(tool) = activity.and_then(|activity| activity.tool.as_ref()) {
                return Some(Finding::timed(
                    EpisodeKind::ToolBlocked,
                    format!(
                        "tool blocked {}: the transcript shows {} called {} ago, {}, with no process under the harness and no output since",
                        ago(now, since),
                        tool.describe(),
                        ago(now, tool.started_at),
                        tool.describe_limit()
                    ),
                    since,
                    None,
                ));
            }
            let moved = match activity {
                Some(activity) if activity.request_since.is_some() => format!(
                    "a model request has been open {} with nothing back",
                    ago(now, activity.request_since.unwrap_or(now))
                ),
                Some(_) => {
                    "the screen, the token counter and the transcript have not moved".to_owned()
                }
                None if turn.tokens.is_some() => {
                    "the transcript and the token counter have not moved".to_owned()
                }
                None => "the screen has not moved".to_owned(),
            };
            return Some(Finding::timed(
                EpisodeKind::StreamSilent,
                format!(
                    "model stream silent {}: {moved} and no tool is running",
                    ago(now, since)
                ),
                since,
                None,
            ));
        }
    }
    None
}

/// How far a finding's own clock may move between passes and still be the same episode.
const CLOCK_SLACK_SECONDS: f64 = 600.0;

/// Words of a verdict line that identify its turn. Only the leading words count, so a pane
/// resized between two passes, which rewraps the line, is still the same turn.
const TURN_WORDS: usize = 8;

/// A verdict line with its whitespace collapsed, for comparing two reads of it.
fn normalized_verdict(verdict: &str) -> String {
    verdict.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether two reads name the same verdict line: one may be a rewrapped
/// fragment of the other, so a word-prefix of the other still matches (#1226).
fn same_verdict(left: &str, right: &str) -> bool {
    let left: Vec<&str> = left.split_whitespace().collect();
    let right: Vec<&str> = right.split_whitespace().collect();
    let (short, long) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    !short.is_empty() && long[..short.len()] == short[..]
}

/// The harness turn a `child-done` verdict belongs to (#1226), read from
/// this observation only: a headless agent's turn number, else the
/// transcript's turn prompt, else its newest progress. `None` when the
/// current read names no turn, and the verdict text alone is the identity.
/// Remembered transcript progress is never a stamp (#3014): it would let
/// memory prove itself, so an empty or gone transcript could suppress a
/// different finish for good, and a finish read with no current stamp
/// would be stored under an older turn's.
fn child_done_turn_stamp(observation: &Observation) -> Option<f64> {
    if let Some(view) = &observation.headless {
        return Some(view.turn as f64);
    }
    observation
        .transcript
        .as_ref()
        .and_then(|activity| activity.prompt_at.or(activity.last_progress_at))
}

/// The turn stamp a finished stamp may carry and compare, which is
/// narrower than [`child_done_turn_stamp`] on purpose. The episode
/// stamp falls back from a turn's prompt to its newest progress, and
/// a headless lane names a turn number, so two of those stamps can
/// measure different things and the same idle turn can read as a
/// newer one. Here an interactive lane names only when its newest
/// turn's prompt arrived, and a headless lane names only when its
/// open turn began; both are the Unix time a turn started, an idle
/// headless lane names none and settles on its exact turn end, and
/// progress alone never becomes identity.
fn stamp_turn_stamp(observation: &Observation) -> Option<f64> {
    if let Some(view) = &observation.headless {
        return view.busy_since;
    }
    observation
        .transcript
        .as_ref()
        .and_then(|activity| activity.prompt_at)
}

/// Whether a verdict this observation carries is proof enough to
/// stamp a finish and rewrite a span. A headless verdict comes from
/// the wrapper's own event log, so it stands on its own. A screen
/// verdict has to have been read through the reply structure: one
/// reply row anywhere on the screen is exactly what keeps
/// [`verdict_line`] out of its fallback, which takes any marker near
/// the bottom, tool output and a prompt echoing `DONE:` included.
/// That fallback isn't proof whoever drew the screen, because a
/// recognised harness whose reply scrolled away (or never rendered)
/// leaves the same bare marker an unrecognised TUI does, and a
/// transcript that names a turn doesn't put the marker in that
/// turn's prose either. The episode and its notice stand either
/// way; only the stamp waits. A dead harness needs none of this,
/// because a gone pane isn't a line anybody echoed.
fn verdict_is_stamp_proof(observation: &Observation) -> bool {
    if observation.headless.is_some() {
        return true;
    }
    if !observation
        .screen
        .as_deref()
        .is_some_and(|screen| screen.lines().any(is_reply_row))
    {
        return false;
    }
    if observation.harness.as_deref().is_some_and(|harness| {
        !crate::unknown_harness::is_unknown(harness) && crate::harness::adapter(harness).is_some()
    }) {
        return true;
    }
    observation.transcript.as_ref().is_some_and(|activity| {
        activity.error.is_none() && (activity.prompt_at.is_some() || !activity.turn_ends.is_empty())
    })
}

/// Whether `detail` is the `child-done` verdict already notified for this
/// agent (#1226): the same harness turn, when both reads name one, else the
/// same verdict text (a rewrapped fragment counts). A screen change that
/// leaves the verdict and its turn alone is not a new finish.
fn child_done_already_notified(
    memory: &AgentMemory,
    detail: &str,
    turn_stamp: Option<f64>,
) -> bool {
    let Some(stored) = &memory.child_done_verdict else {
        return false;
    };
    if let (Some(stored_stamp), Some(stamp)) = (memory.child_done_turn_stamp, turn_stamp) {
        return stored_stamp == stamp;
    }
    same_verdict(stored, &normalized_verdict(detail))
}

/// The turn identity of a verdict line: a hash of its first [`TURN_WORDS`] words.
fn verdict_turn(verdict: &str) -> u64 {
    stable_hash(
        &verdict
            .split_whitespace()
            .take(TURN_WORDS)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Withdraw the unsent notice owed for `episode`, if any is still waiting. An agent has one
/// episode at a time, so any notice of its kind for the agent is that episode's, even one
/// queued before its clock moved with a screen change. A notice that goes
/// unsent is a best-effort `withdrawn` ledger row (#3019).
fn withdraw_pending(
    state: &mut WatchState,
    agent: &str,
    episode: &Episode,
    now: f64,
    options: &WatchAgentsOptions,
) {
    // A notice that reports something the watcher did (an --auto-deliver interrupt) is news
    // even after the condition ended, and the interrupt is what usually ends it.
    digest_ledger::withdraw_notices(state, "episode-ended", now, options, |notice| {
        notice.agent == agent && notice.kind == episode.kind && notice.delivery.is_none()
    });
}

/// Whether a notice of `kind` about `agent` is owed: made, and still waiting to be queued for anyone.
fn owes_notice(state: &WatchState, agent: &str, kind: EpisodeKind) -> bool {
    state
        .pending
        .iter()
        .any(|notice| notice.agent == agent && notice.kind == kind)
}

/// The current harness turn end an idle episode is timed from (#2995), when
/// one is provably current: a headless agent's exact `turn.completed`, else
/// the transcript measurement [`crate::idle::Measurement`] accepts (a turn,
/// request, or foreground tool still open, an unreadable transcript, or a
/// status that is not idle/done yields none). Never creation time, output,
/// file time, or screen stillness.
fn current_turn_end(observation: &Observation, now: f64) -> Option<f64> {
    if let Some(view) = &observation.headless {
        return (observation.status == "idle")
            .then_some(view.turn_completed_at)
            .flatten();
    }
    let measured = crate::idle::Measurement::from_activity(
        now,
        &observation.status,
        observation.transcript.as_ref(),
    );
    measured.idle_seconds.and(measured.last_turn_end_at)
}

/// The escalation wording of an idle notice past its threshold level
/// (#2995), read at send time so the age is the one the recipient sees. The
/// threshold level keeps each kind's own wording.
fn idle_warning(notice: &PendingNotice, now: f64) -> Option<String> {
    let age = crate::turn_state::format_age(now - notice.since);
    match notice.idle_level {
        Some(1) => Some(format!("IDLE WARNING: idle for {age} (4-hour escalation)")),
        Some(2) => Some(format!("IDLE WARNING: idle for {age} (12-hour escalation)")),
        Some(level) if level >= 3 => Some(format!(
            "RED ALERT: idle for {age}, over 24 hours; give it work, stop it, or mark it standing"
        )),
        _ => None,
    }
}

/// Whether `kind` is one of the two readings of a finished turn that
/// notice once per escalation level between them (#3014). A
/// model-provider error is new information and is never one of them.
fn turn_pair(kind: EpisodeKind) -> bool {
    matches!(kind, EpisodeKind::ChildDone | EpisodeKind::IdleNoVerdict)
}

/// The turn notice `memory` remembers, derived from the older finish and
/// episode fields when no #3014 field was written yet.
fn remembered_turn_notice(memory: &AgentMemory) -> Option<TurnNotice> {
    if let Some(notice) = &memory.turn_notice {
        return Some(notice.clone());
    }
    let mut candidates = Vec::new();
    if memory.child_done_verdict.is_some() {
        candidates.push(TurnNotice {
            turn_end_at: memory.child_done_turn_end_at,
            notified_level: memory.child_done_idle_level.unwrap_or(0),
            finish: true,
            notified_at: memory.child_done_notified_at.unwrap_or(0.0),
            seen_working: false,
        });
    }
    if let Some(episode) = memory
        .episode
        .as_ref()
        .filter(|episode| episode.notified && turn_pair(episode.kind))
    {
        let idle = memory
            .idle_episode
            .as_ref()
            .filter(|idle| idle.kind == episode.kind);
        candidates.push(TurnNotice {
            turn_end_at: idle.and_then(|idle| idle.turn_end_at),
            notified_level: idle.and_then(|idle| idle.notified_level).unwrap_or(0),
            finish: episode.kind == EpisodeKind::ChildDone,
            notified_at: episode.notified_at.unwrap_or(episode.since),
            seen_working: false,
        });
    }
    candidates.into_iter().max_by(|left, right| {
        left.notified_at
            .total_cmp(&right.notified_at)
            .then(left.finish.cmp(&right.finish))
    })
}

/// Whether a queued turn notice is the turn now read as `kind` (#3014).
/// Two known ends must be the same exact end, which also proves that a
/// working pass between them was a flicker. Without both ends, an agent
/// seen working since the notice ends its suppression; otherwise only a
/// notified finish suppresses idleness, and only until a new turn is
/// proved: an end materially after the finish was queued is a new turn,
/// while a pass that cannot read an end proves nothing either way.
fn same_turn_notice(notice: &TurnNotice, kind: EpisodeKind, turn_end: Option<f64>) -> bool {
    match (notice.turn_end_at, turn_end) {
        (Some(old), Some(new)) => old == new,
        _ if notice.seen_working => false,
        (None, Some(end)) => {
            notice.finish
                && kind == EpisodeKind::IdleNoVerdict
                && end <= notice.notified_at + CLOCK_SLACK_SECONDS
        }
        (Some(_), None) | (None, None) => notice.finish && kind == EpisodeKind::IdleNoVerdict,
    }
}

/// Whether a pending finish is the turn now read as idle (#3014), by the
/// same rule as [`same_turn_notice`] with the finish's due time as anchor.
fn pending_finish_same_turn(notice: &PendingNotice, turn_end: Option<f64>) -> bool {
    match (notice.turn_end_at, turn_end) {
        (Some(old), Some(new)) => old == new,
        (None, Some(end)) => end <= notice.due_at.unwrap_or(notice.since) + CLOCK_SLACK_SECONDS,
        (Some(_), None) | (None, None) => true,
    }
}

/// The verdict itself in a finish detail (#3014). A headless finish
/// names its turn first (`turn 3: BLOCKED: ...`), so that exact prefix
/// is read through when no configured marker opens the line itself.
fn verdict_text<'a>(detail: &'a str, options: &WatchAgentsOptions) -> &'a str {
    if options
        .markers
        .iter()
        .any(|marker| !marker.is_empty() && detail.starts_with(marker.as_str()))
    {
        return detail;
    }
    detail
        .strip_prefix("turn ")
        .and_then(|rest| rest.split_once(": "))
        .filter(|(turn, _)| !turn.is_empty() && turn.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(detail, |(_, rest)| rest)
}

/// Whether a verdict is `BLOCKED:` by its marker (#3014), never by free
/// text after another marker: `DONE: BLOCKED: none` is a `DONE:` verdict.
/// The exact marker must be in the configured set, and a longer marker
/// that also opens the verdict does not take it out of the set.
fn blocked_verdict(detail: &str, options: &WatchAgentsOptions) -> bool {
    options.markers.iter().any(|marker| marker == "BLOCKED:")
        && verdict_text(detail, options).starts_with("BLOCKED:")
}

/// Whether a notice is urgent (#3014): a blocked agent, a `BLOCKED:`
/// verdict (only when that exact marker is in the configured set), a dead
/// agent, or a red alert over 24 hours. Everything else, a typed harness
/// failure that is no guardrail and a model-provider error below red
/// included, is routine.
fn notice_urgent(notice: &PendingNotice, options: &WatchAgentsOptions) -> bool {
    notice.kind.is_blocked()
        || notice.kind == EpisodeKind::Dead
        || notice.idle_level.is_some_and(|level| level >= 3)
        || (notice.kind == EpisodeKind::ChildDone && blocked_verdict(&notice.detail, options))
}

/// Whether an urgent notice may bypass the interval now. A blocked agent
/// keeps its older bound, once per agent per window, so a prompt that
/// comes and goes is not a stream; a dead agent, a blocked verdict, and a
/// red alert are each once per episode or level already.
fn bypasses_interval(
    state: &WatchState,
    notice: &PendingNotice,
    now: f64,
    options: &WatchAgentsOptions,
) -> bool {
    notice_urgent(notice, options)
        && (!notice.kind.is_blocked()
            || state
                .agents
                .get(&notice.agent)
                .and_then(|memory| memory.blocked_noticed_at)
                .is_none_or(|at| now - at >= options.min_notice_interval.as_secs_f64()))
}

/// One digest notice's line: its kind's line, with an idle escalation
/// (#2995) named first when the notice is one, and a finish's landing
/// holders on the same line (#3014).
fn notice_line(notice: &PendingNotice, now: f64, options: &WatchAgentsOptions) -> String {
    let line = notice.kind.line(&notice.agent, &notice.detail, options);
    let mut line = match idle_warning(notice, now) {
        Some(warning) => {
            let rest = line
                .strip_prefix(&format!("- {}: ", notice.agent))
                .unwrap_or(&line);
            format!("- {}: {warning}: {rest}", notice.agent)
        }
        None => line,
    };
    if notice.parked_review || notice.not_before.is_some_and(|at| now >= at) {
        let rest = line
            .strip_prefix(&format!("- {}: ", notice.agent))
            .unwrap_or(&line)
            .to_owned();
        line = format!("- {}: parked review: {rest}", notice.agent);
    }
    if !notice.next.is_empty() {
        line.push_str(&format!(
            "; Landing queue: {} waited on {} and is next.",
            notice.next.join(", "),
            notice.agent
        ));
    }
    line
}

/// Record that `notice` was durably queued: the agent's episode of that kind is reported. Only
/// here does an episode become `notified`, so the report's `reported` means delivered.
fn mark_notified(state: &mut WatchState, notice: &PendingNotice, now: f64) {
    let Some(memory) = state.agents.get_mut(&notice.agent) else {
        return;
    };
    // A notice an older watcher owed carries no level and can only be the
    // threshold one (#2995).
    let level = notice
        .kind
        .idle_escalation()
        .then(|| notice.idle_level.unwrap_or(0));
    // A notified finish is remembered apart from its episode (#1226): the
    // episode may end and restart around a mass screen change, and the same
    // verdict on the same harness turn must still not be notified again.
    if notice.kind == EpisodeKind::ChildDone {
        memory.child_done_verdict = Some(normalized_verdict(&notice.detail));
        // The notice's own turn wins (#3014): a finish kept while the live
        // episode flipped to idle must not lose its stamp or end.
        memory.child_done_turn_stamp = notice.turn_stamp.or_else(|| {
            memory
                .episode
                .as_ref()
                .filter(|episode| episode.kind == notice.kind)
                .and_then(|episode| episode.turn_stamp)
        });
        memory.child_done_notified_at = Some(now);
        memory.child_done_turn_end_at = notice.turn_end_at.or_else(|| {
            memory
                .idle_episode
                .as_ref()
                .filter(|idle| idle.kind == notice.kind)
                .and_then(|idle| idle.turn_end_at)
        });
        memory.child_done_idle_level = level;
    }
    // One turn, one notice per level between its finish and idle readings
    // (#3014). A model-provider error records nothing here.
    if let (true, Some(level)) = (turn_pair(notice.kind), level) {
        let turn_end_at = notice.turn_end_at.or_else(|| {
            memory
                .idle_episode
                .as_ref()
                .filter(|idle| idle.kind == notice.kind)
                .and_then(|idle| idle.turn_end_at)
        });
        let finish = notice.kind == EpisodeKind::ChildDone;
        // Merge only a proved same turn: an end materially after an
        // end-less notice, or a notice with no end after a known one, is
        // not credited with the older turn's level. Nor is an ambiguous
        // notice below that level: same-turn levels only rise, so one
        // that fired below it is a turn the watcher never saw working,
        // and crediting it would silence its own warnings.
        let old = remembered_turn_notice(memory).filter(|old| {
            // Work seen since the old notice makes this a new turn,
            // unless the exact end proves it was only a flicker.
            let exact = matches!(
                (old.turn_end_at, turn_end_at),
                (Some(left), Some(right)) if left == right
            );
            if old.seen_working && !exact {
                return false;
            }
            match (old.turn_end_at, turn_end_at) {
                (Some(left), Some(right)) => left == right,
                (None, Some(end)) => {
                    end <= old.notified_at + CLOCK_SLACK_SECONDS && level >= old.notified_level
                }
                (Some(_), None) => false,
                (None, None) => level >= old.notified_level,
            }
        });
        memory.turn_notice = Some(match old {
            Some(old) => TurnNotice {
                turn_end_at: turn_end_at.or(old.turn_end_at),
                notified_level: old.notified_level.max(level),
                finish: old.finish || finish,
                notified_at: now,
                seen_working: false,
            },
            None => TurnNotice {
                turn_end_at,
                notified_level: level,
                finish,
                notified_at: now,
                seen_working: false,
            },
        });
    }
    // The live episode of the other turn reading is reported by this
    // notice too, unless its known end proves a different turn.
    let same_episode = |kind: EpisodeKind, end: Option<f64>| {
        kind == notice.kind
            || (turn_pair(kind)
                && turn_pair(notice.kind)
                && !matches!(
                    (notice.turn_end_at, end),
                    (Some(left), Some(right)) if left != right
                ))
    };
    let idle_end = memory
        .idle_episode
        .as_ref()
        .and_then(|idle| idle.turn_end_at);
    if let (Some(idle), Some(level)) = (
        memory
            .idle_episode
            .as_mut()
            .filter(|idle| same_episode(idle.kind, idle.turn_end_at)),
        level,
    ) {
        idle.notified_level = Some(idle.notified_level.map_or(level, |old| old.max(level)));
    }
    if let Some(episode) = memory
        .episode
        .as_mut()
        .filter(|episode| same_episode(episode.kind, idle_end))
    {
        episode.notified = true;
        episode.notified_at = Some(now);
    }
    // The queue beside a verdict is reported by its own notice and
    // no other: the finish beside it keeps its own clock, and a
    // plain stalled episode never coexists with the side one.
    if notice.kind == EpisodeKind::Stalled {
        if let Some(episode) = &mut memory.undelivered {
            episode.notified = true;
            episode.notified_at = Some(now);
        }
    }
}

/// The landing-queue holders still waiting on `agent`, as `NAME (NOTE)`, read when its finish
/// becomes a notice. A `BLOCKED` verdict names nobody. Nothing is released here: the holds are
/// marked released only once the notice naming them is queued for the coordinator. A queue
/// that cannot be read costs only this line: the finish is still reported.
fn waiting_holders(options: &WatchAgentsOptions, agent: &str, verdict: &str) -> Vec<String> {
    let Some(path) = options.landing_queue.as_deref() else {
        return Vec::new();
    };
    if verdict_text(verdict, options).starts_with("BLOCKED") {
        return Vec::new();
    }
    match crate::landing_queue::waiting_on(path, agent) {
        Ok(holds) => holds
            .iter()
            .map(|hold| {
                if hold.note.is_empty() {
                    hold.name.clone()
                } else {
                    format!("{} ({})", hold.name, hold.note)
                }
            })
            .collect(),
        Err(error) => {
            log(format_args!("landing queue: {error}"));
            Vec::new()
        }
    }
}

/// The report row for an episode this pass could not judge, left exactly as it was.
fn held_row(
    observation: &Observation,
    episode: &Episode,
    now: f64,
    options: &WatchAgentsOptions,
    detail: &str,
) -> Value {
    json!({
        "agent": observation.name,
        "kind": episode.kind.as_str(),
        "status": observation.status,
        "since": episode.since,
        "age_seconds": now - episode.since,
        "reported": episode.notified,
        "owed": false,
        "due": now - episode.since >= episode_window(episode, options),
        "detail": detail,
    })
}

/// Seconds `episode` may hold before it is due.
fn episode_window(episode: &Episode, options: &WatchAgentsOptions) -> f64 {
    episode
        .window
        .unwrap_or_else(|| options.threshold(episode.kind).as_secs_f64())
}

/// Bring the counters of the agent's tools and gate steps, its working stretch, and its
/// progress metric up to date with `observation`.
fn remember_work(memory: &mut AgentMemory, observation: &Observation, now: f64) -> bool {
    let mut work_moved = false;
    if let Some(work) = observation.work.as_ref() {
        let mut marks = BTreeMap::new();
        let mut moved = work.items.len() != memory.work.len();
        for item in &work.items {
            let mark = match memory.work.get(&item.key) {
                Some(old) if old.cpu_ticks == item.cpu_ticks && old.io_bytes == item.io_bytes => {
                    old.clone()
                }
                // Moved since the last pass, or first seen: its clock starts now.
                _ => {
                    moved = true;
                    WorkMark {
                        cpu_ticks: item.cpu_ticks,
                        io_bytes: item.io_bytes,
                        changed_at: now,
                    }
                }
            };
            marks.insert(item.key.clone(), mark);
        }
        if moved {
            memory.work_changed_at = now;
        }
        work_moved = moved;
        memory.work = marks;
    } else {
        memory.work.clear();
    }
    let working = observation.status == "working"
        || observation
            .screen
            .as_deref()
            .is_some_and(crate::turn_state::screen_running);
    memory.working_since = if working {
        Some(memory.working_since.unwrap_or(now))
    } else {
        None
    };
    match observation.progress.as_ref() {
        Some(reading) => {
            // A failed read is no evidence of change; the last value stands.
            if let Some(value) = reading.value.as_deref() {
                let hash = stable_hash(value);
                if memory.progress_hash != Some(hash) {
                    memory.progress_hash = Some(hash);
                    memory.progress_changed_at = now;
                }
            } else if memory.progress_hash.is_none() && memory.progress_changed_at == 0.0 {
                memory.progress_changed_at = now;
            }
        }
        None => {
            memory.progress_hash = None;
            memory.progress_changed_at = 0.0;
        }
    }
    work_moved
}

/// Bring the auto-interrupt policy's view of the agent up to date with `observation`: whether
/// anything moved this pass (its screen with the turn timer and queued-input block masked, the
/// counters of a tool under it, its transcript), and for how many passes inside a turn nothing
/// has. A pass outside a turn is not stillness.
fn remember_motion(
    memory: &mut AgentMemory,
    observation: &Observation,
    now: f64,
    work_moved: bool,
) {
    let Some(screen) = observation.screen.as_deref() else {
        return;
    };
    let quiet = stable_hash(&crate::turn_state::quiet_rows(screen));
    let mut moved = work_moved || memory.quiet_hash != Some(quiet);
    memory.quiet_hash = Some(quiet);
    if let Some(at) = observation
        .transcript
        .as_ref()
        .and_then(|activity| activity.last_progress_at)
    {
        if memory.transcript_progress.is_none_or(|seen| at > seen) {
            memory.transcript_progress = Some(at);
            moved = true;
        }
    }
    if let Some(at) = observation
        .transcript
        .as_ref()
        .and_then(|activity| activity.related_progress_at)
    {
        if memory.related_progress.is_none_or(|seen| at > seen) {
            memory.related_progress = Some(at);
            moved = true;
        }
    }
    let in_turn = observation.status == "working" || crate::turn_state::screen_running(screen);
    if moved || !in_turn {
        memory.moved_at = now;
        memory.still_passes = 0;
    } else {
        memory.still_passes = memory.still_passes.saturating_add(1);
    }
}

/// What the transcript says about a still agent, as a clause for a notice.
fn transcript_clause(activity: Option<&Activity>, now: f64) -> String {
    let Some(activity) = activity else {
        return "no transcript found".to_owned();
    };
    if let Some(error) = &activity.error {
        return format!("transcript unreadable: {error}");
    }
    if let Some(tool) = &activity.tool {
        return format!(
            "transcript: {} called {} ago, {}",
            tool.describe(),
            ago(now, tool.started_at),
            tool.describe_limit()
        );
    }
    if let Some(since) = activity.request_since {
        return format!(
            "transcript: a model request open {} with nothing back",
            ago(now, since)
        );
    }
    match (activity.last_output_at, activity.last_output.as_deref()) {
        (Some(at), Some(kind)) => format!(
            "transcript: last model output ({kind}) {} ago",
            ago(now, at)
        ),
        _ => "transcript: no model output in its tail".to_owned(),
    }
}

/// Why `observation`'s turn is due an auto-interrupt now, as a notice clause, or `None` while
/// any condition of [`AutoDeliver`] fails.
fn auto_interrupt_reason(
    memory: &AgentMemory,
    observation: &Observation,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<(String, u64)> {
    let policy = &options.auto_deliver;
    if policy.after.is_zero() || policy.opt_out.contains(&observation.name) {
        return None;
    }
    let screen = observation.screen.as_deref()?;
    // Without a /proc sample a long tool that is still working cannot be ruled out.
    let work = observation.work.as_ref()?;
    let turn = crate::turn_state::read_screen(screen);
    // Only proved input counts (#3046 turn-state-state-failures): a cancelled or
    // expired item does not, and neither does a damaged one or one whose set-aside
    // evidence could not be read, so a phantom prompt never presses Escape.
    let queued = turn.queued + observation.backlog.deliverable;
    if queued == 0
        || observation.status == "blocked"
        || approval_prompt_line(screen, observation.harness.as_deref()).is_some()
        || interactive_prompt(screen, observation.transcript.as_ref())
        || crate::turn_state::composer_draft(screen).is_some()
        || crate::harness::claude::scrolled_below(screen).is_some()
    {
        return None;
    }
    let urgent = observation.backlog.urgent > 0
        || turn
            .queued_preview
            .iter()
            .any(|preview| crate::turn_state::urgent(preview));
    let after = if urgent && !policy.urgent_after.is_zero() {
        policy.urgent_after.min(policy.after)
    } else {
        policy.after
    };
    if memory.still_passes < policy.checks
        || now - memory.moved_at < after.as_secs_f64()
        || memory
            .auto_interrupted_at
            .is_some_and(|at| now - at < policy.after.as_secs_f64())
    {
        return None;
    }
    let tools = if work.items.is_empty() {
        "no tool running".to_owned()
    } else {
        format!("{} tool(s) with no CPU or I/O", work.items.len())
    };
    Some((
        format!(
            "no progress for {} over {} checks (screen unchanged, {tools}; {}); {queued} input(s) queued{}{}",
            ago(now, memory.moved_at),
            memory.still_passes,
            transcript_clause(observation.transcript.as_ref(), now),
            if urgent { ", marked urgent" } else { "" },
            observation.backlog.incomplete_suffix(),
        ),
        stable_hash(&crate::turn_state::quiet_rows(screen)),
    ))
}

/// Tools that wait on the user: a turn parked in one is not stuck, and Escape would answer it.
const INTERACTIVE_TOOLS: [&str; 5] = [
    "AskUserQuestion",
    "ExitPlanMode",
    "request_user_input",
    "ask_user",
    "ask_followup_question",
];

/// Phrases, lowercased, of dialogs wider than [`approval_prompt_line`]'s list (`Do you want to
/// make this edit to ...?`, `Would you like to make the following edits?`, menu hints), read only
/// to keep the auto-interrupt away from them: Escape on a dialog answers it.
const DIALOG_HINTS: [&str; 6] = [
    "do you want to",
    "would you like to",
    "enter to select",
    "enter to confirm",
    "esc to cancel",
    "↑/↓ to navigate",
];

/// Whether the bottom of `screen`, or the transcript's open call, shows the agent waiting on a
/// person rather than stuck.
pub(crate) fn interactive_prompt(screen: &str, activity: Option<&Activity>) -> bool {
    if activity
        .and_then(|activity| activity.tool.as_ref())
        .is_some_and(|tool| INTERACTIVE_TOOLS.contains(&tool.name.as_str()))
    {
        return true;
    }
    let lines: Vec<&str> = screen.lines().collect();
    lines[lines.len().saturating_sub(PROMPT_WINDOW_LINES)..]
        .iter()
        .any(|line| {
            let lowered = line.to_ascii_lowercase();
            DIALOG_HINTS.iter().any(|hint| lowered.contains(hint))
        })
}

/// [`update_episode_proved`] without its proof, for tests that
/// only judge the episode row. The pass itself always wants the
/// proof, because a lane it couldn't judge stamps nothing.
#[cfg(test)]
fn update_episode(
    state: &mut WatchState,
    observation: &Observation,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<Value> {
    update_episode_proved(state, observation, now, options).0
}

/// What a judged lane proved this pass. The token and the strict
/// turn stamp come from the observation itself, never from episode
/// memory or a later control view: the episode's stamp may name
/// progress rather than a prompt, and a successor may already stand
/// under this name by the time the pass writes anything.
#[allow(clippy::too_many_arguments)]
fn pass_proof(
    observation: &Observation,
    now: f64,
    kind: Option<EpisodeKind>,
    detail: String,
    since: Option<f64>,
    due: bool,
    working_passes: u32,
    turn_end: Option<f64>,
) -> finished::PassProof {
    finished::PassProof {
        agent: observation.name.clone(),
        status: observation.status.clone(),
        kind,
        detail,
        since,
        due,
        turn_stamp: stamp_turn_stamp(observation),
        turn_end: turn_end.or_else(|| current_turn_end(observation, now)),
        token: observation.record_token.clone(),
        verdict_proof: verdict_is_stamp_proof(observation),
        working_passes,
    }
}

/// Judge the queue a headless verdict stands beside, as its own
/// episode in [`AgentMemory::undelivered`]. One live episode per
/// lane can't carry both facts without one ending the other: a
/// `stalled` finding in place of the verdict would withdraw the
/// unsent finish notice and lose the stamp proof, while the verdict
/// alone left a wrapper that hadn't delivered ordinary work for
/// hours raising nothing at all. So the finish stays the primary
/// episode and the queue gets a side one, timed from its oldest
/// deliverable item and due after the same window the plain
/// stalled-queue finding uses (the wrapper delivers at once, so
/// that window is the dead threshold, not the screen-stall one).
/// The side episode owes one notice per oldest-item clock; the
/// finish's idle escalations are untouched, and work actually
/// delivered ends the side episode with its unsent notice on the
/// next pass that can judge the lane. An unreadable log never
/// reaches here, so the episode freezes with the primary one, and
/// a finish-only lane owes no alarm, because the pause suppresses
/// ordinary news there too.
fn update_undelivered(
    state: &mut WatchState,
    memory: &mut AgentMemory,
    observation: &Observation,
    kind: Option<EpisodeKind>,
    now: f64,
    options: &WatchAgentsOptions,
) {
    let beside_verdict = kind == Some(EpisodeKind::ChildDone)
        && observation.headless.is_some()
        && observation.status == "idle"
        && !observation.finish_only
        && observation.backlog.deliverable > 0;
    if !beside_verdict {
        if let Some(cleared) = memory.undelivered.take() {
            withdraw_pending(state, &observation.name, &cleared, now, options);
        }
        return;
    }
    let since = now - observation.backlog.oldest_waiting_seconds.unwrap_or(0.0);
    // A different oldest item is a new failure to deliver, by the
    // same clock rule the primary episodes use; jitter inside one
    // item's age isn't.
    if let Some(cleared) = memory
        .undelivered
        .take_if(|episode| (episode.since - since).abs() >= CLOCK_SLACK_SECONDS)
    {
        withdraw_pending(state, &observation.name, &cleared, now, options);
    }
    let mut episode = memory.undelivered.clone().unwrap_or(Episode {
        kind: EpisodeKind::Stalled,
        since,
        notified: false,
        notified_at: None,
        turn: None,
        turn_stamp: None,
        window: Some(options.dead.as_secs_f64()),
    });
    episode.window = Some(options.dead.as_secs_f64());
    let due = now - episode.since >= episode_window(&episode, options);
    memory.undelivered = Some(episode.clone());
    if due
        && !episode.notified
        && !options.check_only
        && !owes_notice(state, &observation.name, EpisodeKind::Stalled)
    {
        state.pending.push(PendingNotice {
            not_before: None,
            parked_review: false,
            agent: observation.name.clone(),
            kind: EpisodeKind::Stalled,
            since: episode.since,
            detail: format!(
                "idle with {} input(s) queued for {} beside its verdict; the wrapper has not \
                 delivered them{}",
                observation.backlog.deliverable,
                crate::turn_state::format_age((now - episode.since).max(0.0)),
                observation.backlog.incomplete_suffix()
            ),
            next: Vec::new(),
            recipient: observation
                .recipient
                .clone()
                .filter(|recipient| *recipient != options.coordinator),
            redirected: false,
            redirected_from: None,
            delivery: None,
            retry: Retry::default(),
            idle_level: None,
            due_at: Some(now),
            turn_end_at: None,
            turn_stamp: None,
        });
    }
}

/// Append at most one new notice for `observation`, after
/// updating its episode memory, and return the live episode row
/// beside the evidence the pass actually has. A lane
/// the pass couldn't judge (unreadable, or scrolled up over the
/// condition) returns no proof, so a finished stamp is never written
/// or cleared on a held episode.
fn update_episode_proved(
    state: &mut WatchState,
    observation: &Observation,
    now: f64,
    options: &WatchAgentsOptions,
) -> (Option<Value>, Option<finished::PassProof>) {
    // A headless agent's log stands in for its screen: new events are new output.
    let hash = match &observation.headless {
        Some(view) => stable_hash(&format!("h{}", view.last_seq)),
        None => screen_hash(observation.screen.as_deref()),
    };
    let mut memory = state
        .agents
        .get(&observation.name)
        .cloned()
        .unwrap_or_default();
    // An unreadable screen is no evidence either way: a transient read failure must
    // neither clear a live episode nor restart its clock. The episode freezes until
    // the screen can be read again; only `gone` classifies without one.
    if observation.status != "gone"
        && ((observation.screen.is_none() && observation.headless.is_none())
            || observation
                .headless
                .as_ref()
                .is_some_and(|view| view.unreadable.is_some()))
    {
        return (
            memory.episode.as_ref().map(|episode| {
                held_row(
                    observation,
                    episode,
                    now,
                    options,
                    "screen or event log unreadable this pass; episode held",
                )
            }),
            None,
        );
    }
    if memory.screen_hash != hash {
        memory.screen_hash = hash;
        memory.screen_changed_at = now;
        // New output is progress: a stall, if any, is a new episode from here,
        // and its unsent notice is withdrawn with it.
        if let Some(episode) = &memory.episode {
            if episode.kind == EpisodeKind::Stalled {
                let cleared = episode.clone();
                withdraw_pending(state, &observation.name, &cleared, now, options);
                memory.episode = None;
            }
        }
    }
    let work_moved = remember_work(&mut memory, observation, now);
    remember_motion(&mut memory, observation, now, work_moved);
    memory.working_passes = if observation.status == "working" {
        memory.working_passes.saturating_add(1)
    } else {
        0
    };
    let working_passes = memory.working_passes;
    // A screen-only agent seen working has begun a new turn, so its last
    // notified finish is spent (#1226). With a transcript the turn stamp
    // itself tells a new turn from the old one, and a flicker through
    // `working` must not spend it.
    if observation.status == "working"
        && observation.headless.is_none()
        && observation.transcript.is_none()
    {
        memory.child_done_verdict = None;
        memory.child_done_turn_stamp = None;
        memory.child_done_notified_at = None;
        memory.child_done_turn_end_at = None;
        memory.child_done_idle_level = None;
        // Seen working also spends the turn notice (#3014), so idleness
        // after the new turn is not suppressed by the old finish.
        memory.turn_notice = None;
    } else if observation.status == "working" {
        // With a transcript or a headless log the verdict memory stands,
        // because a turn stamp may still name the old turn, but the work
        // is recorded on the turn notice (#3014): a transcript that
        // names no end cannot suppress the next turn for ever merely by
        // existing. Only the exact end, or the same stamp for a finish,
        // later proves this pass was a flicker ([`same_turn_notice`]).
        if let Some(mut notice) = remembered_turn_notice(&memory) {
            notice.seen_working = true;
            memory.turn_notice = Some(notice);
        }
    }
    // A standing agent rests idle by design: only its idle-without-verdict finding is dropped.
    // A finish-only lane (paused) keeps only the two findings a stamp
    // can stand on; a prompt, a stall, or idleness there is the
    // pause working as intended, not news.
    let found = classify(observation, options, &memory, now)
        .filter(|finding| {
            !(finding.kind == EpisodeKind::IdleNoVerdict && is_standing(observation, options))
                && (!observation.finish_only
                    || matches!(finding.kind, EpisodeKind::ChildDone | EpisodeKind::Dead))
        })
        .map(|finding| (finding.kind, finding.detail, finding.since, finding.window));
    // A view scrolled up hides whatever would show progress or a verdict, so neither a stall
    // nor idleness nor a finish can be judged from it, however long it holds still. No clock
    // runs while it shows: an episode of the condition it seems to show is kept only once
    // reported, so it is not reported twice, and any other episode ends here with its unsent
    // notice. Scrolling back to the bottom changes the screen, so a stall, idle, or finish
    // clock starts again from there.
    // A growing count already changed the screen above, which ended any stall. A prompt is
    // still read: it is drawn at the bottom.
    if let Some(below) = observation.screen.as_deref().and_then(scrolled_below) {
        if let Some((
            kind @ (EpisodeKind::Stalled
            | EpisodeKind::IdleNoVerdict
            | EpisodeKind::ChildDone
            | EpisodeKind::StreamSilent
            | EpisodeKind::ToolBlocked
            | EpisodeKind::BackgroundWait),
            ..,
        )) = found
        {
            let owed = owes_notice(state, &observation.name, kind);
            if let Some(cleared) = memory
                .episode
                .take_if(|episode| !((episode.notified || owed) && episode.kind == kind))
            {
                withdraw_pending(state, &observation.name, &cleared, now, options);
            }
            let row = memory.episode.as_ref().map(|episode| {
                held_row(
                    observation,
                    episode,
                    now,
                    options,
                    &format!("view scrolled up with {below} new message(s) below it; episode held"),
                )
            });
            state.agents.insert(observation.name.clone(), memory);
            return (row, None);
        }
    }
    // Recovered, or moved to a different condition: an unsent notice for the old
    // episode is withdrawn, so a rate-limit window cannot deliver stale news. A
    // notice already queued for the coordinator cannot be unsent. One
    // exception (#3014): a finish still waiting for its digest, read now
    // as idle without a verdict, is judged by its turn below first, so a
    // verdict that stops being recognised is not lost to the interval.
    if let Some(cleared) = &memory.episode {
        let finish_to_idle = cleared.kind == EpisodeKind::ChildDone
            && found
                .as_ref()
                .is_some_and(|(kind, ..)| *kind == EpisodeKind::IdleNoVerdict);
        if !finish_to_idle
            && found
                .as_ref()
                .is_none_or(|(kind, ..)| *kind != cleared.kind)
        {
            let cleared = cleared.clone();
            withdraw_pending(state, &observation.name, &cleared, now, options);
        }
    }
    let Some((kind, detail, given_since, window)) = found else {
        // No verdict stands, so no queue stands beside one either.
        update_undelivered(state, &mut memory, observation, None, now, options);
        memory.episode = None;
        memory.idle_episode = None;
        memory.stale_background = None;
        state.agents.insert(observation.name.clone(), memory);
        // Nothing wrong is still evidence: a lane proved working, or
        // idle on a newer turn, clears a stale finished stamp.
        return (
            None,
            Some(pass_proof(
                observation,
                now,
                None,
                String::new(),
                None,
                false,
                working_passes,
                None,
            )),
        );
    };
    // The queue beside a headless verdict, before the primary notice
    // below: a lane that moved from a verdict to the plain stalled
    // finding loses its side notice here rather than owing two
    // `stalled` lines for one queue.
    update_undelivered(state, &mut memory, observation, Some(kind), now, options);
    // Stale display (#1991): the screen counts background work, no shell
    // runs under the harness, and the work list is empty (the sample has no
    // tools — that is what selected this detail in `classify`). Report it
    // once as info, then stay silent while the line is unchanged; a changed
    // count or a live process (a different finding) re-flags.
    let stale_key = (kind == EpisodeKind::BackgroundWait
        && detail.contains("but no shell runs under its harness"))
    .then(|| detail.clone());
    if let Some(key) = &stale_key {
        let already = memory.stale_background.as_deref() == Some(key.as_str())
            && memory
                .episode
                .as_ref()
                .is_some_and(|episode| episode.kind == EpisodeKind::BackgroundWait)
            && (memory
                .episode
                .as_ref()
                .is_some_and(|episode| episode.notified)
                || owes_notice(state, &observation.name, kind));
        if already {
            let since = memory.episode.as_ref().map(|episode| episode.since);
            state.agents.insert(observation.name.clone(), memory);
            return (
                None,
                Some(pass_proof(
                    observation,
                    now,
                    Some(kind),
                    detail,
                    since,
                    false,
                    working_passes,
                    None,
                )),
            );
        }
        if memory.stale_background.as_deref() != Some(key.as_str()) {
            memory.stale_background = Some(key.clone());
            memory.episode = None;
        }
    } else {
        memory.stale_background = None;
    }
    // A finish with a different verdict line is a later turn: the earlier episode ends here,
    // with its unsent notice, and the new one is reported in its own right. A condition that
    // carries its own clock is a new episode when that clock moved by more than a few minutes
    // (a new turn, a new step, a metric that moved and stopped again).
    let turn = (kind == EpisodeKind::ChildDone).then(|| verdict_turn(&detail));
    // An idle episode is timed from the current harness turn end when one
    // is known (#2995), and a different end is a new episode however short
    // the missed turn between them was -- the end is exact, so no clock
    // slack applies. An API error's recorded time is that turn's end even
    // when the transcript measurement cannot vouch for it. A legacy episode
    // remembers no end: it adopts the current one below, keeping the one
    // notice it may already have sent.
    let turn_end = kind
        .idle_escalation()
        .then(|| {
            current_turn_end(observation, now).or_else(|| {
                (kind == EpisodeKind::ApiError)
                    .then_some(given_since)
                    .flatten()
            })
        })
        .flatten();
    let remembered_end = memory
        .idle_episode
        .as_ref()
        .filter(|idle| {
            idle.kind == kind
                && memory
                    .episode
                    .as_ref()
                    .is_some_and(|episode| episode.kind == kind)
        })
        .and_then(|idle| idle.turn_end_at);
    // The live episode's end wins over the last notified finish's: once a
    // new finish's episode stands, its end differing from that older finish
    // must not end it again on every pass before its notice is sent.
    let finish_end = (kind == EpisodeKind::ChildDone)
        .then_some(memory.child_done_turn_end_at)
        .flatten();
    // With no remembered end (older or fallback state), an end materially
    // after the episode was seen or notified is a turn that ran during
    // downtime, not the same turn adopted (#2995). A same-turn end precedes
    // first-seen; slack covers a screen read idle just before it.
    let unremembered_anchor = memory
        .episode
        .as_ref()
        .filter(|episode| episode.kind == kind)
        .map(|episode| {
            episode
                .since
                .max(episode.notified_at.unwrap_or(episode.since))
        })
        .or_else(|| {
            (kind == EpisodeKind::ChildDone)
                .then_some(memory.child_done_notified_at)
                .flatten()
        });
    let new_turn_end = matches!(
        (remembered_end.or(finish_end), turn_end),
        (Some(old), Some(new)) if old != new
    ) || (remembered_end.or(finish_end).is_none()
        && matches!((unremembered_anchor, turn_end),
            (Some(anchor), Some(end)) if end > anchor + CLOCK_SLACK_SECONDS));
    if new_turn_end {
        if let Some(cleared) = memory.episode.take_if(|episode| episode.kind == kind) {
            withdraw_pending(state, &observation.name, &cleared, now, options);
        }
        memory.idle_episode = None;
    }
    if let Some(cleared) = memory.episode.take_if(|episode| {
        episode.kind == kind
            && (episode.turn != turn
                // A turn's age may be read from its timer one pass and the watcher's own clock
                // the next, so a turn-queued episode keeps its first clock.
                || (kind != EpisodeKind::TurnQueued
                    && given_since
                        .is_some_and(|since| (episode.since - since).abs() >= CLOCK_SLACK_SECONDS)))
    }) {
        withdraw_pending(state, &observation.name, &cleared, now, options);
    }
    // The idle state that belongs to the episode still live, if any: a
    // verdict or clock change above ended the episode, and its state with it.
    let previous_idle = memory.idle_episode.clone().filter(|idle| {
        idle.kind == kind
            && memory
                .episode
                .as_ref()
                .is_some_and(|episode| episode.kind == kind)
    });
    // A turn end read on an earlier pass stands through a pass that cannot
    // read one (a transcript hiccup), rather than reverting to first-seen.
    let turn_end = turn_end.or(previous_idle.as_ref().and_then(|idle| idle.turn_end_at));
    // A finish still waiting for its digest (#3014): the same turn read
    // as idle owes nothing beside it, and the verdict line is the one
    // that goes out. A proved new turn withdraws the stale finish, as a
    // kind change always did.
    let pending_finish = if kind == EpisodeKind::IdleNoVerdict {
        match state
            .pending
            .iter()
            .find(|notice| {
                notice.agent == observation.name && notice.kind == EpisodeKind::ChildDone
            })
            .cloned()
        {
            Some(finish) if pending_finish_same_turn(&finish, turn_end) => true,
            Some(finish) => {
                digest_ledger::withdraw_notices(state, "episode-ended", now, options, |notice| {
                    notice.key() == finish.key()
                });
                false
            }
            None => false,
        }
    } else {
        false
    };
    // A finish is keyed on its verdict and harness turn, not on the screen
    // (#1226): its clock does not move when the screen changes around an
    // unchanged verdict. The stamp is this observation's own, never
    // remembered progress ([`child_done_turn_stamp`]).
    let turn_stamp = (kind == EpisodeKind::ChildDone)
        .then(|| child_done_turn_stamp(observation))
        .flatten();
    // The same turn already queued under either reading (#3014).
    let mut remembered_notice = turn_pair(kind)
        .then(|| remembered_turn_notice(&memory))
        .flatten();
    if remembered_notice.as_ref().is_some_and(|notice| {
        matches!(
            (notice.turn_end_at, turn_end),
            (Some(old), Some(new)) if old == new
        ) || (notice.finish
            && !new_turn_end
            && !matches!(
                (notice.turn_end_at, turn_end),
                (Some(old), Some(new)) if old != new
            )
            && !matches!(
                (finish_end, turn_end),
                (Some(old), Some(new)) if old != new
            )
            && memory.child_done_verdict.is_some()
            && memory.child_done_turn_stamp.is_some()
            && memory.child_done_turn_stamp == turn_stamp)
    }) {
        // The exact end, or the same stamp read from this observation for
        // the notified finish, proves a working pass since the notice was
        // a flicker, so a later pass that cannot read an end or a verdict
        // does not spend the notice on that flicker after all.
        if let Some(notice) = &mut remembered_notice {
            notice.seen_working = false;
        }
        if let Some(notice) = &mut memory.turn_notice {
            notice.seen_working = false;
        }
    }
    let turn_notice = remembered_notice
        .clone()
        .filter(|notice| same_turn_notice(notice, kind, turn_end));
    // A stall is timed from the last screen change, not from the first working poll:
    // an agent that works for an hour with changing output, then stops changing,
    // has been stalled only since it stopped.
    // Idle with a known turn end is timed from that end (#2995). Without
    // one it keeps the old clock: Herdr can report a Claude Code agent idle
    // while its output still streams, and new output is not idleness.
    // A new turn end is a new finish even when the verdict text and the
    // older turn stamp cannot tell the two turns apart (#2995). Work
    // seen since the last notice is a new finish too (#3014), unless
    // the exact end or the same harness turn stamp proves a flicker:
    // an empty transcript names no turn, so its mere presence must not
    // keep the verdict text suppressing every later turn.
    let spent_by_working = remembered_notice.as_ref().is_some_and(|notice| {
        notice.seen_working
            && !matches!(
                (notice.turn_end_at, turn_end),
                (Some(old), Some(new)) if old == new
            )
            && !(memory.child_done_turn_stamp.is_some()
                && memory.child_done_turn_stamp == turn_stamp)
    });
    let already_notified = kind == EpisodeKind::ChildDone
        && !new_turn_end
        && !spent_by_working
        && !matches!((finish_end, turn_end), (Some(old), Some(new)) if old != new)
        && child_done_already_notified(&memory, &detail, turn_stamp);
    let since = match (turn_end, kind, given_since) {
        (Some(end), _, _) => end,
        // The finding's own clock, kept steady across passes against a jittering screen timer.
        (None, _, Some(given)) => match &memory.episode {
            Some(episode) if episode.kind == kind => episode.since,
            _ => given,
        },
        (None, EpisodeKind::Stalled, None) => memory.screen_changed_at,
        (None, EpisodeKind::ChildDone, None) => match &memory.episode {
            Some(episode) if episode.kind == kind => episode.since,
            _ => now,
        },
        (None, EpisodeKind::IdleNoVerdict, None) => match &memory.episode {
            Some(episode) if episode.kind == kind => episode.since.max(memory.screen_changed_at),
            _ => now,
        },
        (None, _, None) => match &memory.episode {
            Some(episode) if episode.kind == kind => episode.since,
            _ => now,
        },
    };
    let notified_at = memory
        .episode
        .as_ref()
        .filter(|episode| episode.kind == kind && episode.notified)
        .map(|episode| episode.notified_at);
    // An unchanged verdict already notified stays notified even when its
    // episode was ended and restarted around a mass screen change (#1226).
    let notified_at = if already_notified {
        Some(memory.child_done_notified_at)
    } else if notified_at.is_some() {
        notified_at
    } else {
        turn_notice.as_ref().map(|notice| Some(notice.notified_at))
    };
    let notified = notified_at.is_some();
    // The highest idle level already durably notified (#2995). A notified
    // episode with no remembered level is a legacy one, credited with the
    // threshold level alone -- the only notice an older watcher could
    // send -- so adopting the current end repeats nothing at that level,
    // while a 4-hour, 12-hour, or red warning it never got still fires. A
    // finish restarted around a cleared episode keeps its remembered level,
    // and so does the same turn under its other reading (#3014).
    let notified_level = kind
        .idle_escalation()
        .then(|| {
            [
                previous_idle.as_ref().and_then(|idle| idle.notified_level),
                already_notified.then(|| memory.child_done_idle_level.unwrap_or(0)),
                turn_notice.as_ref().map(|notice| notice.notified_level),
                notified.then_some(0),
            ]
            .into_iter()
            .flatten()
            .max()
        })
        .flatten();
    let episode = Episode {
        kind,
        since,
        notified,
        notified_at: notified_at.flatten(),
        turn,
        turn_stamp,
        window,
    };
    let due = now - since >= episode_window(&episode, options);
    let window = episode_window(&episode, options);
    memory.episode = Some(episode);
    memory.idle_episode = kind.idle_escalation().then_some(IdleEpisode {
        kind,
        turn_end_at: turn_end,
        notified_level,
    });
    let age = now - since;
    // An idle episode owes the highest level now due above the one already
    // notified (#2995): the configured threshold, 4 hours, 12 hours, red
    // over 24 hours. First seen late, it owes that one warning, not every
    // level it slept through. Every other kind owes its one notice.
    let idle_level = kind
        .idle_escalation()
        .then(|| crate::idle::due_level(age, window))
        .flatten();
    // The first finish reading of a turn already told as idle (#3014).
    // A routine verdict still waits for the next level, and carries its
    // landing holders then; a `BLOCKED:` verdict is urgent information
    // the idle line never carried, so it owes a notice at this level
    // instead of waiting hours for the next one.
    let first_finish =
        kind == EpisodeKind::ChildDone && turn_notice.as_ref().is_some_and(|notice| !notice.finish);
    let notice_due = !pending_finish
        && (if kind.idle_escalation() {
            idle_level.is_some_and(|level| notified_level.is_none_or(|old| level > old))
        } else {
            due && !notified
        } || (first_finish && idle_level.is_some() && blocked_verdict(&detail, options)));
    // A check-only pass reports what is due without consuming the episode's one
    // report: nothing is queued and `notified` is left alone. The episode owes at most one
    // notice at a time, whatever its clock has done since that notice was made: `notified` is
    // set only once a send of it succeeds ([`mark_notified`]), so until then a later pass must
    // not owe a second -- an escalation whose predecessor is still owed waits for it.
    // A finish-only lane owes no notice: its episode exists so the
    // stamp (and a dead episode's clock) can stand, while the pause
    // keeps suppressing the ordinary news it always suppressed.
    if notice_due
        && !observation.finish_only
        && !options.check_only
        && !owes_notice(state, &observation.name, kind)
    {
        state.pending.push(PendingNotice {
            not_before: None,
            parked_review: false,
            agent: observation.name.clone(),
            kind,
            since,
            // Landing holders ride the finish's first notice, at whatever
            // level it was first seen, a finish first read after its turn
            // was told as idle included; a later escalation of a finish
            // already told does not name them again.
            next: if turn.is_some() && (!notified || first_finish) {
                waiting_holders(options, &observation.name, &detail)
            } else {
                Vec::new()
            },
            detail: detail.clone(),
            recipient: observation
                .recipient
                .clone()
                .filter(|recipient| *recipient != options.coordinator),
            redirected: false,
            redirected_from: None,
            delivery: None,
            retry: Retry::default(),
            idle_level,
            due_at: Some(now),
            turn_end_at: turn_end,
            turn_stamp,
        });
    }
    let row = memory.episode.as_ref().map(|episode| {
        let mut row = json!({
            "agent": observation.name,
            "kind": episode.kind.as_str(),
            "status": observation.status,
            "since": episode.since,
            "age_seconds": age,
            "reported": episode.notified,
            "owed": false,
            "due": due,
            "detail": detail.clone(),
        });
        if stale_key.is_some() {
            row["level"] = json!("info");
        }
        if observation.pinned {
            row["pinned"] = json!(true);
        }
        if let Some(level) = idle_level {
            row["idle_level"] = json!(level);
        }
        if let Some(end) = turn_end {
            row["turn_end_at"] = json!(end);
        }
        if let Some(undelivered) = &memory.undelivered {
            row["undelivered"] = json!({
                "kind": undelivered.kind.as_str(),
                "since": undelivered.since,
                "age_seconds": now - undelivered.since,
                "reported": undelivered.notified,
                "due": now - undelivered.since >= episode_window(undelivered, options),
            });
        }
        row
    });
    state.agents.insert(observation.name.clone(), memory);
    let proof = pass_proof(
        observation,
        now,
        Some(kind),
        detail,
        Some(since),
        due,
        working_passes,
        turn_end,
    );
    (row, Some(proof))
}

/// Every notice and status page still waiting for a digest.
fn pending_count(state: &WatchState) -> usize {
    state.pending.len() + state.pending_status.len()
}

/// The keys already in an unconfirmed batch.
fn batched_keys(state: &WatchState) -> Vec<String> {
    state
        .batches
        .iter()
        .flat_map(|batch| batch.keys.iter().cloned())
        .collect()
}

/// One digest durably queued this pass, for the finish and status rows.
struct SentDigest {
    message_id: String,
    recipient: String,
    outcome: String,
    keys: Vec<String>,
}

/// One batch send's report row, and the digest when it was queued.
struct BatchSend {
    row: Value,
    sent: Option<SentDigest>,
}

/// Fold a recipient's failed batches back into its pending lines when
/// an unbatched notice may bypass the interval for that recipient
/// (#3014), so the urgent digest carries the routine lines a due or
/// retry-waiting batch holds instead of leaving them as prompts beside
/// it, and stuck batches cannot starve it under the routine cap. Only
/// a batch proved rebatchable ([`Notifier::notice_rebatchable`]) is
/// folded: one that reached the queue, or cannot be proved either way,
/// keeps its own ID and schedule, and the urgent notice goes out past
/// the cap without repeating it. The folded shape is persisted with
/// the urgent batch before that send ([`send_batch`]).
fn claim_failed_batches_for_urgent(
    state: &mut WatchState,
    notifier: &mut dyn Notifier,
    now: f64,
    options: &WatchAgentsOptions,
) {
    let batched = batched_keys(state);
    let mut recipients: Vec<Option<String>> = Vec::new();
    for notice in &state.pending {
        // A held red alert is urgent in name only: parking said this
        // lane may sit, so it claims no failed batch either.
        if !batched.contains(&notice.key())
            && !finished::notice_held(notice, now)
            && bypasses_interval(state, notice, now, options)
            && !recipients.contains(&notice.recipient)
        {
            recipients.push(notice.recipient.clone());
        }
    }
    if recipients.is_empty() {
        return;
    }
    let live: Vec<String> = state
        .pending
        .iter()
        .map(PendingNotice::key)
        .chain(state.pending_status.iter().map(PendingStatusPage::key))
        .collect();
    state.batches.retain(|batch| {
        if !recipients.contains(&batch.recipient) {
            return true;
        }
        if !batch.keys.iter().any(|key| live.contains(key)) {
            return false;
        }
        notifier.notice_rebatchable(
            batch.recipient.as_deref().unwrap_or(&options.coordinator),
            &batch.message_id,
        ) != Some(true)
    });
}

/// Take the pacing reminders the drains wrote under this watcher's
/// state directory into the digest (#3131), one line per sender and
/// recipient per hour. The file is renamed aside first, so a drain
/// appending during the read starts a fresh file instead of losing
/// its row to the removal, and a leftover from a killed pass is read
/// on the next one. A sender the digest cannot message — owner
/// console input, or a bridge request with no agent sender — routes
/// the reminder to the recipient, who is the lane that can
/// consolidate; a reminder for nobody registered redirects to the
/// coordinator through the ordinary failed-batch path. Check-only
/// passes never call this, so they consume nothing.
fn ingest_pacing_reminders(state: &mut WatchState, directory: &Path, now: f64) {
    let aside = directory.join("pacing-reminders.ingesting.jsonl");
    if !aside.exists() {
        let _ = fs::rename(directory.join("pacing-reminders.jsonl"), &aside);
    }
    let Ok(text) = fs::read_to_string(&aside) else {
        return;
    };
    let _ = fs::remove_file(&aside);
    state
        .pacing_reminded
        .retain(|_, at| now - *at < 2.0 * 3600.0);
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (Some(sender), Some(recipient)) = (
            row["sender"].as_str().filter(|name| !name.is_empty()),
            row["recipient"].as_str().filter(|name| !name.is_empty()),
        ) else {
            continue;
        };
        let at = row["at"].as_f64().unwrap_or(now);
        let request = format!("pacing:{sender}:{recipient}:{}", (at as u64) / 3600);
        if state.pacing_reminded.contains_key(&request)
            || state
                .pending_status
                .iter()
                .any(|page| page.request == request)
        {
            continue;
        }
        let spent = row["spent"].as_u64().unwrap_or_default();
        let budget = row["budget"].as_u64().unwrap_or_default();
        let deliver_to = if sender.contains('@') || sender == "owner" {
            recipient
        } else {
            sender
        };
        state.pacing_reminded.insert(request.clone(), now);
        state.pending_status.push(PendingStatusPage {
            request,
            agent: recipient.to_owned(),
            heading: "pacing".to_owned(),
            detail: format!(
                "pacing: the owner budget for {recipient} is exhausted \
                 ({spent}/{budget} owner deliveries in an hour, latest from {sender}); \
                 consolidate into a wide lane and send fewer, larger verdicts"
            ),
            pages_before: 0,
            due_at: now,
            recipient: Some(deliver_to.to_owned()),
            redirected: false,
        });
    }
}

/// Send the pending notices and status pages, finishes included, as the
/// interval allows (#3014). Every batch whose earlier send failed is tried
/// again once its own backoff has passed, and the notices in no batch go
/// out in a new digest per recipient, so a batch that cannot be delivered
/// holds up no other notice, not even a later one for the same recipient.
/// An urgent notice bypasses the interval and the routine batch cap,
/// carries that recipient's pending routine lines in the same message
/// ([`claim_failed_batches_for_urgent`]), and resets the interval.
/// Returns the report row of the first send, with any later sends of the
/// same pass under `more` (with nothing sent, why), and every digest
/// queued.
fn flush_notices(
    state: &mut WatchState,
    notifier: &mut dyn Notifier,
    now: f64,
    options: &WatchAgentsOptions,
) -> (Value, Vec<SentDigest>) {
    if options.check_only {
        return (
            json!({"sent": false, "reason": "check only", "waiting": pending_count(state)}),
            Vec::new(),
        );
    }
    // Every flush path comes through here — the full pass, the quick
    // check, and the rest between passes, tier-0 included — so the
    // failed-rebuild guard is judged here and nowhere else. Batches
    // already formed wait with the rest: their recipient was chosen
    // before the stamps too, and a retry minutes later is exactly
    // the old-tree routing the guard exists to stop.
    if let Some(error) = &state.routing_blocked {
        return (
            json!({
                "sent": false,
                "reason": "the control view couldn't be rebuilt",
                "error": error,
                "waiting": pending_count(state),
            }),
            Vec::new(),
        );
    }
    let mut rows = Vec::new();
    let mut sent = Vec::new();
    // Before any retry: a due failed batch must not go out alone beside
    // the urgent notice that can carry it.
    claim_failed_batches_for_urgent(state, notifier, now, options);
    let retries: Vec<String> = state
        .batches
        .iter()
        .filter(|batch| !batch.retry.waiting(now))
        .map(|batch| batch.message_id.clone())
        .collect();
    let mut record = |send: Option<BatchSend>, rows: &mut Vec<Value>| {
        if let Some(send) = send {
            rows.push(send.row);
            if let Some(digest) = send.sent {
                sent.push(digest);
            }
        }
    };
    for message_id in retries {
        let send = send_batch(state, notifier, &message_id, now, options);
        record(send, &mut rows);
    }
    // Each new batch takes every unbatched notice for its recipient, and a notice changes
    // recipient at most once (a manager's failed batch is redirected to the coordinator), so
    // this ends. Claiming again each round lets an urgent notice a retry
    // just redirected carry its new recipient's failed lines too.
    loop {
        claim_failed_batches_for_urgent(state, notifier, now, options);
        let Some(message_id) = open_batch(state, now, options) else {
            break;
        };
        let send = send_batch(state, notifier, &message_id, now, options);
        record(send, &mut rows);
    }
    // Urgent and ordinary work overtook it; tier0 goes last, and
    // only to a recipient its gate opened for.
    for send in tier0::flush(state, notifier, now, options) {
        record(Some(send), &mut rows);
    }
    if rows.is_empty() {
        let batched = batched_keys(state);
        let unbatched: Vec<&PendingNotice> = state
            .pending
            .iter()
            .filter(|notice| !batched.contains(&notice.key()))
            .collect();
        if !unbatched.is_empty()
            || state
                .pending_status
                .iter()
                .any(|page| !batched.contains(&page.key()))
        {
            // Held notices alone aren't a rate limit, and calling them
            // one would send an operator hunting the wrong bound.
            let held_only = !state
                .pending_status
                .iter()
                .any(|page| !batched.contains(&page.key()))
                && unbatched
                    .iter()
                    .all(|notice| finished::notice_held(notice, now));
            return (
                json!({
                    "sent": false,
                    "reason": if held_only { "parked review" } else { "rate limited" },
                    "waiting": pending_count(state),
                    "held": unbatched
                        .iter()
                        .filter(|notice| finished::notice_held(notice, now))
                        .count(),
                }),
                sent,
            );
        }
        if let Some(retry_at) = state
            .batches
            .iter()
            .filter_map(|batch| batch.retry.at)
            .reduce(f64::min)
        {
            return (
                json!({
                    "sent": false,
                    "reason": "waiting to retry a failed send",
                    "retry_in_seconds": (retry_at - now).max(0.0),
                    "waiting": pending_count(state),
                }),
                sent,
            );
        }
        return (json!({"sent": false, "reason": "nothing to report"}), sent);
    }
    let mut first = rows.remove(0);
    if !rows.is_empty() {
        first["more"] = json!(rows);
    }
    (first, sent)
}

/// The rate limit for `recipient` (`None`, the coordinator) still holds
/// at `now`. Zero never holds, even when the clock moved back past the
/// last digest: it means one digest per pass.
fn rate_limited(
    state: &WatchState,
    recipient: Option<&str>,
    now: f64,
    options: &WatchAgentsOptions,
) -> bool {
    if options.min_notice_interval.is_zero() {
        return false;
    }
    let last = match recipient {
        None => state.last_notice_at,
        Some(recipient) => state.last_notice_by.get(recipient).copied(),
    };
    last.is_some_and(|last| now - last < options.min_notice_interval.as_secs_f64())
}

/// Start a batch of every pending notice and status page, finishes
/// included, that is in no batch yet and is for the first recipient whose
/// interval allows a message and that has fewer than
/// [`BATCHES_PER_RECIPIENT`] batches unconfirmed, or that is owed an
/// urgent notice ([`bypasses_interval`]), which bypasses the interval
/// and the routine cap alike. Zero interval allows a digest every pass.
/// Returns its message ID, or `None` when no recipient may be sent one
/// now.
fn open_batch(state: &mut WatchState, now: f64, options: &WatchAgentsOptions) -> Option<String> {
    let batched = batched_keys(state);
    // A parked hold keeps a notice out of the batch intent and out
    // of the rate-limit arithmetic entirely, rather than late in one.
    let open = |notice: &PendingNotice| {
        !batched.contains(&notice.key())
            && !tier0::is_tier0(notice, options)
            && !finished::notice_held(notice, now)
    };
    let open_page = |page: &PendingStatusPage| !batched.contains(&page.key());
    let mut recipients: Vec<Option<String>> = Vec::new();
    for recipient in state
        .pending
        .iter()
        .filter(|notice| open(notice))
        .map(|notice| &notice.recipient)
        .chain(
            state
                .pending_status
                .iter()
                .filter(|page| open_page(page))
                .map(|page| &page.recipient),
        )
    {
        if !recipients.contains(recipient) {
            recipients.push(recipient.clone());
        }
    }
    let unconfirmed = |recipient: &Option<String>| {
        state
            .batches
            .iter()
            .filter(|batch| batch.recipient == *recipient)
            .count()
    };
    // Urgency is news at once (#3014): its notice, and whatever routine
    // lines wait beside it for the same recipient, go out without waiting
    // for the interval, so urgency never leaves a second prompt beside it.
    let urgent = |recipient: &Option<String>| {
        state.pending.iter().any(|notice| {
            open(notice)
                && notice.recipient == *recipient
                && bypasses_interval(state, notice, now, options)
        })
    };
    let recipient = recipients.into_iter().find(|recipient| {
        let urgent = urgent(recipient);
        urgent
            || (!rate_limited(state, recipient.as_deref(), now, options)
                && unconfirmed(recipient) < BATCHES_PER_RECIPIENT)
    })?;
    let keys: Vec<String> = state
        .pending
        .iter()
        .filter(|notice| open(notice) && notice.recipient == recipient)
        .map(PendingNotice::key)
        .chain(
            state
                .pending_status
                .iter()
                .filter(|page| open_page(page) && page.recipient == recipient)
                .map(PendingStatusPage::key),
        )
        .collect();
    let message_id = batch_id(&keys, recipient.as_deref(), 0);
    state.batches.push(InflightBatch {
        message_id: message_id.clone(),
        keys,
        recipient,
        retry: Retry::default(),
        generation: 0,
    });
    Some(message_id)
}

/// One digest's lines (#3014): urgent first, then the order notices
/// became due, one line per notice. A status request for an agent with an
/// episode notice in the digest is part of that agent's line; with none,
/// an agent's requests are one routine line of their own. An
/// auto-interrupt is the coordinator's news about what the watcher did,
/// so no status request rides its line.
fn digest_lines(
    notices: &[PendingNotice],
    pages: &[PendingStatusPage],
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<String> {
    let mut attached: Vec<String> = Vec::new();
    let mut entries: Vec<(bool, f64, usize, String)> = Vec::new();
    for (index, notice) in notices.iter().enumerate() {
        let mut line = notice_line(notice, now, options);
        if notice.kind != EpisodeKind::AutoInterrupt
            && !notices[..index].iter().any(|earlier| {
                earlier.agent == notice.agent && earlier.kind != EpisodeKind::AutoInterrupt
            })
        {
            for page in pages.iter().filter(|page| page.agent == notice.agent) {
                line.push_str(&format!("; {}", page.detail));
                attached.push(page.key());
            }
        }
        entries.push((
            notice_urgent(notice, options),
            notice.due_at.unwrap_or(f64::NEG_INFINITY),
            index,
            line,
        ));
    }
    let mut standalone: Vec<(&str, f64, usize, Vec<&str>)> = Vec::new();
    for (index, page) in pages
        .iter()
        .enumerate()
        .filter(|(_, page)| !attached.contains(&page.key()))
    {
        match standalone
            .iter_mut()
            .find(|(agent, ..)| *agent == page.agent)
        {
            Some((_, due, _, details)) => {
                *due = due.min(page.due_at);
                details.push(&page.detail);
            }
            None => standalone.push((&page.agent, page.due_at, index, vec![&page.detail])),
        }
    }
    for (agent, due, index, details) in standalone {
        entries.push((
            false,
            due,
            notices.len() + index,
            format!("- {agent}: {}", details.join("; ")),
        ));
    }
    entries.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then(left.1.total_cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });
    entries.into_iter().map(|(_, _, _, line)| line).collect()
}

/// Send the batch `message_id` and return its report row, or `None` when every notice in it
/// was withdrawn since it was made (the batch is dropped). On success its notices are
/// delivered, their episodes reported, landing holds released, and status
/// pages recorded; a failed digest does none of that. On failure it stays,
/// to be tried again after its backoff, unless it was for a manager, whose
/// notices go to the coordinator instead.
fn send_batch(
    state: &mut WatchState,
    notifier: &mut dyn Notifier,
    message_id: &str,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<BatchSend> {
    let index = state
        .batches
        .iter()
        .position(|batch| batch.message_id == message_id)?;
    let batch = state.batches[index].clone();
    let notices: Vec<PendingNotice> = state
        .pending
        .iter()
        .filter(|notice| batch.keys.contains(&notice.key()))
        .cloned()
        .collect();
    let pages: Vec<PendingStatusPage> = state
        .pending_status
        .iter()
        .filter(|page| batch.keys.contains(&page.key()))
        .cloned()
        .collect();
    if notices.is_empty() && pages.is_empty() {
        state.batches.remove(index);
        return None;
    }
    // The intent before the send (#3014): the batch, its ID, and the
    // notices in it are persisted first, so a watcher killed between
    // queueing and the end-of-pass save retries this batch under this
    // ID instead of folding its notices into a new digest with whatever
    // became due meanwhile. A state that cannot be written sends
    // nothing; the batch stays for a later pass, with no send failure
    // or backoff recorded for a send that never happened.
    if let Some(path) = state.state_path.clone() {
        if let Err(error) = save_state(state, &path) {
            return Some(BatchSend {
                row: json!({
                    "sent": false,
                    "message_id": batch.message_id,
                    "reason": format!(
                        "cannot persist the batch intent before sending: {error}; nothing was sent"
                    ),
                    "waiting": pending_count(state),
                }),
                sent: None,
            });
        }
    }
    let lines = digest_lines(&notices, &pages, now, options);
    let text = format!(
        "[agentctl daemon] {} agent(s) need attention:\n{}\nInspect with `agentctl status NAME` and `agentctl read NAME`. The watcher never answers prompts itself.",
        lines.len(),
        lines.join("\n")
    );
    let recipient = batch.recipient.as_deref().unwrap_or(&options.coordinator);
    // A digest carries distinct once-only notices, so it expires but never
    // supersedes another recipient's or another episode's notice: a
    // per-recipient key would silently discard the other lanes' notices in
    // the batch it replaced (#1157, #3014). A status repage instead waits
    // while its last digest is proved still queued.
    // A red alert is the last level (#2995): no later pass supersedes it,
    // so a batch carrying one never expires unread.
    let batch_ttl = if notices
        .iter()
        .any(|notice| notice.idle_level.is_some_and(|level| level >= 3))
    {
        None
    } else {
        Some((options.min_notice_interval * 2).max(NOTICE_TTL))
    };
    match notifier.notify_expiring_with_kind(
        SendKind::WatcherNotice,
        recipient,
        &text,
        &batch.message_id,
        batch_ttl,
        None,
    ) {
        Ok(outcome) => {
            // The keys and due times still in this batch, before they
            // leave state below (#3019). Only a send that returned an
            // outcome is recorded, `cancelled` included, and a ledger that
            // cannot be written leaves that outcome standing, with the
            // failure on its report row and in state.
            let ledger_error = digest_ledger::record_digest(
                state, &batch, &outcome, &notices, &pages, now, options,
            );
            for notice in &notices {
                mark_notified(state, notice, now);
                if notice.kind.is_blocked() {
                    if let Some(memory) = state.agents.get_mut(&notice.agent) {
                        memory.blocked_noticed_at = Some(now);
                    }
                }
                // The holders this finish named have now been told about;
                // a later finish must not name them again. Only a queued
                // digest releases a hold (#3014).
                if notice.kind == EpisodeKind::ChildDone {
                    if let (false, Some(path)) =
                        (notice.next.is_empty(), options.landing_queue.as_deref())
                    {
                        if let Err(error) = crate::landing_queue::release_after(
                            path,
                            &notice.agent,
                            &notice.key(),
                            now,
                        ) {
                            log(format_args!("landing queue: {error}"));
                        }
                    }
                }
            }
            for page in pages.iter().filter(|page| !page.is_pacing()) {
                let record = state
                    .status_pages
                    .entry(page.request.clone())
                    .or_insert_with(|| status_requests::PageRecord {
                        agent: page.agent.clone(),
                        heading: page.heading.clone(),
                        first_paged: now,
                        last_paged: now,
                        pages: page.pages_before,
                    });
                record.last_paged = now;
                record.pages = page.pages_before + 1;
                state.status_digests.insert(
                    page.request.clone(),
                    StatusDigest {
                        recipient: recipient.to_owned(),
                        message_id: batch.message_id.clone(),
                    },
                );
            }
            state
                .pending
                .retain(|notice| !batch.keys.contains(&notice.key()));
            state
                .pending_status
                .retain(|page| !batch.keys.contains(&page.key()));
            state.batches.remove(index);
            match batch.recipient.as_deref() {
                None => state.last_notice_at = Some(now),
                Some(other) => {
                    state.last_notice_by.insert(other.to_owned(), now);
                }
            }
            let mut row = json!({"sent": true, "message_id": batch.message_id, "outcome": outcome, "notices": notices.len() + pages.len()});
            if let Some(other) = batch.recipient.as_deref() {
                row["recipient"] = json!(other);
            }
            if batch.retry.failures > 0 {
                row["failures_before"] = json!(batch.retry.failures);
            }
            if let Some(error) = ledger_error {
                row["ledger_error"] = json!(error);
            }
            Some(BatchSend {
                row,
                sent: Some(SentDigest {
                    message_id: batch.message_id.clone(),
                    recipient: recipient.to_owned(),
                    outcome,
                    keys: notices
                        .iter()
                        .map(PendingNotice::key)
                        .chain(pages.iter().map(PendingStatusPage::key))
                        .collect(),
                }),
            })
        }
        Err(error) => {
            // A manager that could not take its batch (stopped, renamed, paused since) must not
            // hold every later notice behind it: its notices go to the coordinator instead, in a
            // batch of their own. One that did reach the manager's queue may then be read twice,
            // which is a lesser harm than a notice nobody reads.
            if let Some(manager) = batch.recipient.as_deref() {
                for notice in &mut state.pending {
                    if batch.keys.contains(&notice.key()) {
                        notice.recipient = None;
                        notice.redirected = true;
                        notice.redirected_from = Some(manager.to_string());
                    }
                }
                for page in &mut state.pending_status {
                    if batch.keys.contains(&page.key()) {
                        page.recipient = None;
                        page.redirected = true;
                    }
                }
                state.batches.remove(index);
                return Some(BatchSend {
                    row: json!({
                        "sent": false,
                        "message_id": batch.message_id,
                        "recipient": manager,
                        "reason": format!("{error}; its notices go to the coordinator instead"),
                        "redirected": true,
                        "waiting": pending_count(state),
                    }),
                    sent: None,
                });
            }
            let reason = error.to_string();
            let waiting = pending_count(state);
            let kept = &mut state.batches[index];
            let delay = kept.retry.failed(now, &reason, options);
            let mut row = json!({
                "sent": false,
                "message_id": batch.message_id,
                "reason": reason,
                "failures": kept.retry.failures,
                "retry_in_seconds": delay,
                "waiting": waiting,
            });
            if kept.retry.failures % REBATCH_AFTER_FAILURES == 0 {
                kept.generation += 1;
                kept.message_id = batch_id(&kept.keys, kept.recipient.as_deref(), kept.generation);
                row["next_message_id"] = json!(kept.message_id);
            }
            Some(BatchSend { row, sent: None })
        }
    }
}

/// One report row per finish that was pending when the pass flushed
/// (#3014): the digest it rode in, or that it is still waiting, in a
/// failed batch or for the interval. The pass's `ok` and `--once` rules
/// read the episode rows as before; this only keeps a finish visible
/// beside the digest that now carries it.
fn child_done_rows(
    state: &WatchState,
    finishes: &[PendingNotice],
    sent: &[SentDigest],
    now: f64,
) -> Vec<Value> {
    finishes
        .iter()
        .map(|notice| {
            let key = notice.key();
            if let Some(digest) = sent.iter().find(|digest| digest.keys.contains(&key)) {
                return json!({
                    "agent": notice.agent,
                    "sent": true,
                    "message_id": digest.message_id,
                    "digest": digest.message_id,
                    "recipient": digest.recipient,
                    "outcome": digest.outcome,
                    "next": notice.next,
                });
            }
            let mut row = json!({
                "agent": notice.agent,
                "sent": false,
                "waiting": true,
                "reason": "waiting for the next digest",
                "next": notice.next,
            });
            if let Some(batch) = state.batches.iter().find(|batch| batch.keys.contains(&key)) {
                row["message_id"] = json!(batch.message_id);
                row["digest"] = json!(batch.message_id);
                if let Some(error) = &batch.retry.error {
                    row["reason"] = json!(error);
                }
                if batch.retry.failures > 0 {
                    row["failures"] = json!(batch.retry.failures);
                }
                if let Some(at) = batch.retry.at {
                    row["retry_in_seconds"] = json!((at - now).max(0.0));
                }
            }
            row
        })
        .collect()
}

/// Whom to tell about `agent` this pass, `None` for the coordinator: its nearest reachable
/// manager, as the probe found it, unless that manager cannot act on a notice now
/// ([`takes_notices`]), in which case the walk goes on up the managed_by chain, each step being
/// the skipped manager's own nearest reachable manager. A lane this pass didn't observe —
/// unchecked, paused, cloud, or simply absent — still has a place in the rebuilt control
/// view, so the walk reads that view beside the observations rather than leaving a waiting
/// notice with whoever managed the lane when the notice was made. A cycle ends at the
/// coordinator.
fn recipient_for(
    state: &WatchState,
    observations: &[Observation],
    control: Option<&ControlFacts>,
    agent: &str,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<String> {
    let nearest = |name: &str| {
        observations
            .iter()
            .find(|row| row.name == name)
            .and_then(|row| row.recipient.clone())
            .or_else(|| {
                let facts = control?;
                finished::sink_recipient(
                    facts.node(name)?.recipient.as_deref(),
                    facts.designated.as_deref(),
                    &options.coordinator,
                )
            })
            .filter(|recipient| *recipient != options.coordinator)
    };
    let mut seen = vec![agent.to_owned()];
    let mut recipient = nearest(agent);
    while let Some(manager) = recipient {
        if seen.contains(&manager) {
            return None;
        }
        if state
            .agents
            .get(&manager)
            .is_none_or(|memory| takes_notices(memory, now, options))
        {
            return Some(manager);
        }
        recipient = nearest(&manager);
        seen.push(manager);
    }
    None
}

/// Every route this pass can decide: each observed lane, and each
/// lane the rebuilt control view names whether the pass observed it
/// or not. Pending notices, status pages, and remembered routes all
/// read this one map, so an unobserved lane's waiting notice moves
/// with the tree instead of landing on a manager who finished.
fn routes_for(
    state: &WatchState,
    observations: &[Observation],
    control: Option<&ControlFacts>,
    now: f64,
    options: &WatchAgentsOptions,
) -> BTreeMap<String, Option<String>> {
    let names: BTreeSet<String> = observations
        .iter()
        .map(|row| row.name.clone())
        .chain(
            control
                .into_iter()
                .flat_map(|facts| facts.nodes.iter().map(|node| node.name.clone())),
        )
        .collect();
    names
        .into_iter()
        .map(|name| {
            let route = recipient_for(state, observations, control, &name, now, options);
            (name, route)
        })
        .collect()
}

/// Whether a manager can read a notice about one of its agents. One the watcher is itself
/// reporting at an approval prompt, unreachable, stopped by a harness failure, or inside a turn
/// its input waits behind cannot: the notice would sit in its queue unread. An idle manager,
/// with or without a verdict, still takes them, since a queued message starts its next turn and
/// it may be waiting on the very agents the notices are about.
fn takes_notices(memory: &AgentMemory, now: f64, options: &WatchAgentsOptions) -> bool {
    let Some(episode) = memory.episode.as_ref() else {
        return true;
    };
    match episode.kind {
        EpisodeKind::ApprovalPrompt
        | EpisodeKind::Dead
        | EpisodeKind::TurnQueued
        | EpisodeKind::Stuck(_) => now - episode.since < episode_window(episode, options),
        _ => true,
    }
}

/// The routes one pass decided, cloned for a sweep that sends
/// directly. Episode notices already follow the role walk, with
/// the configured coordinator overriding the sink alone; direct
/// sends used to skip the walk entirely and mail the configured
/// name about every lane on the host, managers or no managers.
/// A sweep clones this at its start, since it borrows the state
/// mutably for its own episodes while it sends.
#[derive(Clone, Debug, Default)]
struct DirectRoutes {
    designated: Option<String>,
    routes: BTreeMap<String, Option<String>>,
}

fn direct_routes(state: &WatchState) -> DirectRoutes {
    // A blocked pass built no routes it can defend: its control
    // read failed, so `pass_routes` and every memory's route still
    // carry an earlier pass's tree, which the change that broke
    // routing (a designation race, a handover) may have rewired
    // underneath. Episode notices already fall back to the sink
    // here; direct sends join them rather than mailing a manager
    // nobody proved still holds the lane.
    if state.routing_blocked.is_some() {
        return DirectRoutes::default();
    }
    let mut routes: BTreeMap<String, Option<String>> = state
        .agents
        .iter()
        .map(|(name, memory)| (name.clone(), memory.route.clone()))
        .collect();
    routes.extend(
        state
            .pass_routes
            .iter()
            .map(|(name, route)| (name.clone(), route.clone())),
    );
    DirectRoutes {
        designated: state.pass_designated.clone(),
        routes,
    }
}

impl DirectRoutes {
    /// Who may be told about `subject`'s own queue or composer
    /// (#844 watch-notice-route): the manager the role walk chose,
    /// walking on up while that manager's own queue is jammed, then
    /// the configured sink, then each `--notice-fallback` in order.
    /// Never `subject` itself and never an agent in `jammed`,
    /// because a notice queued there waits behind the very jam it
    /// reports; one sat in a stuck coordinator's composer while
    /// hundreds more starved its real messages. The sink is still
    /// the configured name rather than the designated one, for the
    /// reason episode notices keep: an explicit `--coordinator`
    /// overrides the sink alone, while every manager the walk chose
    /// keeps its notice. `None` means no agent can be told, and the
    /// caller logs the notice and raises one owner alarm
    /// ([`alarm_owner`]).
    fn route(
        &self,
        subject: &str,
        jammed: &BTreeSet<String>,
        options: &WatchAgentsOptions,
    ) -> Option<String> {
        let mut seen = BTreeSet::from([subject.to_owned()]);
        let mut current = subject.to_owned();
        while let Some(manager) = self.routes.get(&current).cloned().flatten() {
            if !seen.insert(manager.clone()) {
                break;
            }
            if manager != subject && !jammed.contains(&manager) {
                return Some(manager);
            }
            current = manager;
        }
        std::iter::once(options.coordinator.as_str())
            .chain(options.notice_fallback.iter().map(String::as_str))
            .find(|candidate| *candidate != subject && !jammed.contains(*candidate))
            .map(str::to_owned)
    }

    /// Whether `agent` holds the coordinator role this pass. With
    /// nobody designated, or no pass rebuilt yet, the configured
    /// name is the only coordinator anybody named, so it answers
    /// here rather than nobody doing so.
    fn is_coordinator(&self, agent: &str, options: &WatchAgentsOptions) -> bool {
        self.designated.as_deref().unwrap_or(&options.coordinator) == agent
    }
}

/// Who a standalone status page goes to (#3014): the agent's manager as
/// the last pass routed it, else the designated coordinator, else the
/// fallbacks, never the subject or an agent whose deliveries are jammed
/// (#844). The outer `None` is nobody;
/// the inner `None` is the configured coordinator, as a batch names it.
fn status_recipient(
    state: &WatchState,
    agent: &str,
    coordinator: &str,
    jammed: &BTreeSet<String>,
    options: &WatchAgentsOptions,
) -> Option<Option<String>> {
    let manager = direct_routes(state).routes.get(agent).cloned().flatten();
    let recipient = manager
        .as_deref()
        .into_iter()
        .chain([coordinator])
        .chain(options.notice_fallback.iter().map(String::as_str))
        .find(|candidate| *candidate != agent && !jammed.contains(*candidate))
        .map(|recipient| (recipient != options.coordinator).then(|| recipient.to_owned()));
    recipient
}

/// The unbatched episode notice a status request rides beside, if any.
/// A notice already in a failed batch keeps that batch's identity, so a
/// page due later is a routine line in the next digest instead of
/// rewriting a message that may already be queued.
fn digest_episode(state: &WatchState, agent: &str, batched: &[String]) -> Option<PendingNotice> {
    state
        .pending
        .iter()
        .find(|notice| {
            notice.agent == agent
                && notice.kind != EpisodeKind::AutoInterrupt
                && !batched.contains(&notice.key())
        })
        .cloned()
}

/// Name the digest each status row rode in, once the pass has flushed.
fn finish_status_rows(report: &mut Value, sent: &[SentDigest]) {
    let Some(pages) = report.get_mut("pages").and_then(Value::as_array_mut) else {
        return;
    };
    for row in pages {
        let Some(key) = row["key"].as_str().map(str::to_owned) else {
            continue;
        };
        if let Some(digest) = sent.iter().find(|digest| digest.keys.contains(&key)) {
            row["sent"] = json!({"to": digest.recipient, "outcome": digest.outcome});
            row["digest"] = json!(digest.message_id);
            row["waiting"] = json!(false);
        }
    }
}

/// Owe a digest line for each open status-file request that is due (#862
/// watch-status-requests, #3014): one never paged, one whose last page is
/// `repage_minutes` old, and one whose agent `went_idle` this pass, with
/// the idle-edge floor `due_pages` already keeps. A request for an agent
/// with an episode notice pending is one line on that agent in its
/// manager's digest; with none it is a routine digest line for that
/// manager, not a page to the top. A page is recorded only once its
/// digest is queued, its identity names the request and how many pages
/// it had, and a repage waits while the last digest is proved still
/// queued, so one live copy per request waits anywhere. With nobody
/// unjammed to tell, the owner's alarm stays direct. An agent the scan
/// could not prove keeps its page records, pending pages and digest
/// records, and the row names it under `errors`, while known agents
/// still page and close normally; a configuration or listing error
/// leaves all of that state untouched (#3042
/// status-request-state-failures). Returns the report row, or null
/// without a configuration.
fn report_status_requests(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    went_idle: &BTreeSet<String>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    // The role and the sink part here. The designated coordinator
    // alone is skipped, and with nobody designated nobody is: a
    // stale `--coordinator`, or a designation nobody can resolve,
    // leaves the lane that name belongs to ordinary, and its status
    // requests still count. Pages still sink somewhere, though, so
    // the sink falls back to the configured name.
    let designated = probe.designated_coordinator();
    let coordinator = designated
        .clone()
        .unwrap_or_else(|| options.coordinator.clone());
    let skip: BTreeSet<String> = designated.into_iter().collect();
    let found = match probe.status_requests(&skip, now) {
        Ok(Some(found)) => found,
        Ok(None) => {
            state.status_pages.clear();
            digest_ledger::withdraw_pages(
                state,
                "status-requests-unconfigured",
                now,
                options,
                |page| !page.is_pacing(),
            );
            state.status_digests.clear();
            return Value::Null;
        }
        Err(error) => {
            // No configuration or agent set was proved, so proved
            // paging state is not this pass's to move.
            log(format_args!("status requests: {error}"));
            return json!({"error": error});
        }
    };
    let unknown: BTreeSet<String> = found
        .problems
        .iter()
        .map(|problem| problem.agent.clone())
        .collect();
    let repage = found.config.repage_minutes as f64 * 60.0;
    let due = status_requests::due_pages(
        &found.open,
        &unknown,
        &mut state.status_pages,
        now,
        repage,
        went_idle,
    );
    // Agents this pass found jammed: a delivery lock waited on too long, or a stale queue held
    // by a refusal.
    let jammed: BTreeSet<String> = state
        .jams_reported
        .keys()
        .chain(state.held_reported.keys())
        .cloned()
        .collect();
    // An answered or edited request owes nothing, even in a failed batch:
    // the batch sends what beside it is still true. An unknown agent's
    // page and digest stand: their absence proved no answer.
    let open: BTreeSet<String> = found
        .open
        .iter()
        .map(status_requests::OpenRequest::key)
        .collect();
    digest_ledger::withdraw_pages(state, "status-request-closed", now, options, |page| {
        !page.is_pacing() && !open.contains(&page.request) && !unknown.contains(&page.agent)
    });
    state.status_digests.retain(|request, _| {
        open.contains(request)
            || status_requests::key_agent(request).is_some_and(|agent| unknown.contains(agent))
    });
    let batched = batched_keys(state);
    if !options.check_only {
        // Whom a waiting page goes to is decided again each pass, as an
        // episode notice is: beside its agent's episode when one is now
        // pending, else its manager now. A redirected page stays with
        // the coordinator, and a page in a batch keeps that batch.
        let updates: Vec<(String, Option<String>, bool)> = state
            .pending_status
            .iter()
            .filter(|page| !page.is_pacing() && !batched.contains(&page.key()))
            .filter_map(|page| {
                if let Some(episode) = digest_episode(state, &page.agent, &batched) {
                    Some((page.key(), episode.recipient, episode.redirected))
                } else if page.redirected {
                    None
                } else {
                    status_recipient(state, &page.agent, &coordinator, &jammed, options)
                        .map(|recipient| (page.key(), recipient, false))
                }
            })
            .collect();
        for (key, recipient, redirected) in updates {
            if let Some(page) = state
                .pending_status
                .iter_mut()
                .find(|page| page.key() == key)
            {
                page.recipient = recipient;
                page.redirected = redirected;
            }
        }
    }
    let mut pages = Vec::new();
    for (request, reason) in due {
        let mut row = json!({
            "agent": request.agent,
            "heading": request.heading,
            "reason": reason.as_str(),
            "age_minutes": request.age_minutes,
        });
        if options.check_only {
            row["due"] = json!(true);
            pages.push(row);
            continue;
        }
        // Due again only because its digest has not been queued yet: the
        // waiting page is the one copy, whatever reason this pass gives.
        if let Some(page) = state
            .pending_status
            .iter()
            .find(|page| page.request == request.key())
        {
            row["key"] = json!(page.key());
            row["waiting"] = json!(true);
            pages.push(row);
            continue;
        }
        // One live copy per request (#1157, #3014): a digest must never
        // supersede the other lanes beside a status line, so a repage
        // waits until the last copy is no longer proved queued. It is
        // not recorded, so the next pass judges it again.
        if let Some(last) = state.status_digests.get(&request.key()).cloned() {
            if notifier.notice_waiting(&last.recipient, &last.message_id) == Some(true) {
                row["waiting"] = json!(true);
                row["digest"] = json!(last.message_id);
                pages.push(row);
                continue;
            }
        }
        let pages_before = state
            .status_pages
            .get(&request.key())
            .map_or(0, |record| record.pages);
        let text = status_requests::page_text(&request, reason, &found.config);
        let episode = digest_episode(state, &request.agent, &batched);
        let routed = match &episode {
            Some(episode) => Some((episode.recipient.clone(), episode.redirected)),
            None => status_recipient(state, &request.agent, &coordinator, &jammed, options)
                .map(|recipient| (recipient, false)),
        };
        match routed {
            Some((recipient, redirected)) => {
                let page = PendingStatusPage {
                    request: request.key(),
                    agent: request.agent.clone(),
                    heading: request.heading.clone(),
                    detail: text.replace('\n', " "),
                    pages_before,
                    due_at: now,
                    recipient,
                    redirected,
                };
                row["key"] = json!(page.key());
                row["waiting"] = json!(true);
                state.pending_status.push(page);
            }
            // Nobody unjammed to tell: the owner alarm stays direct, and
            // counts as the page only once raised.
            None => {
                let message_id = format!(
                    "status-request-{:016x}",
                    stable_hash(&format!("{}\n{pages_before}", request.key()))
                );
                match alarm_owner(notifier, &text, &message_id) {
                    (true, alarm) => {
                        status_requests::record_page(&mut state.status_pages, &request, now);
                        state.status_digests.remove(&request.key());
                        row["sent"] = alarm;
                    }
                    (false, alarm) => {
                        row["error"] = alarm["error"].clone();
                    }
                }
            }
        }
        pages.push(row);
    }
    let mut row = json!({
        "open": found.open.len(),
        "waiting": status_requests::scan_waiting_line(&found.open, &found.problems, false),
        "pages": pages,
    });
    if !found.problems.is_empty() {
        row["errors"] = json!(found.problems);
    }
    row
}

/// Raise the one owner alarm for a notice no agent can be told, logging it either way, and
/// return the row fields that record the outcome.
fn alarm_owner(notifier: &mut dyn Notifier, text: &str, alarm_id: &str) -> (bool, Value) {
    log(format_args!(
        "no agent can be told without queueing it behind the jam it reports; owner alarm \
         {alarm_id}: {text}"
    ));
    match notifier.owner_alarm(text, alarm_id) {
        Ok(outcome) => (true, json!({"owner_alarm": alarm_id, "outcome": outcome})),
        Err(error) => {
            log(format_args!("owner alarm {alarm_id} not raised: {error}"));
            (
                false,
                json!({"owner_alarm": alarm_id, "error": error.to_string()}),
            )
        }
    }
}

/// Send a notice about `subject`'s own queue or composer, at watcher rank, to whoever
/// the pass's [`DirectRoutes`] pick, or, with no one, log it and raise the owner alarm.
/// Returns the outcome as row fields; an error means nothing was queued or raised.
fn tell_about(
    routes: &DirectRoutes,
    notifier: &mut dyn Notifier,
    subject: &str,
    jammed: &BTreeSet<String>,
    text: &str,
    message_id: &str,
    options: &WatchAgentsOptions,
) -> Result<Value> {
    tell_about_expiring(
        routes, notifier, subject, jammed, text, message_id, options, None, None,
    )
}

/// [`tell_about`] for a periodic automated notice, with its TTL and supersede key (#1157).
#[allow(clippy::too_many_arguments)]
fn tell_about_expiring(
    routes: &DirectRoutes,
    notifier: &mut dyn Notifier,
    subject: &str,
    jammed: &BTreeSet<String>,
    text: &str,
    message_id: &str,
    options: &WatchAgentsOptions,
    ttl: Option<Duration>,
    supersede_key: Option<&str>,
) -> Result<Value> {
    match routes.route(subject, jammed, options) {
        Some(recipient) => notifier
            .notify_urgent_expiring_with_kind(
                SendKind::WatcherNotice,
                &recipient,
                text,
                message_id,
                ttl,
                supersede_key,
            )
            .map(|outcome| json!({"to": recipient, "outcome": outcome})),
        None => match alarm_owner(notifier, text, message_id) {
            (true, row) => Ok(row),
            (false, row) => Err(fail(row["error"].as_str().unwrap_or("owner alarm failed"))),
        },
    }
}

/// Hourly deterministic health sweep (#3100 slice 2, dry-run): the coordinator
/// first, then every observed lane, one verdict row each and, for a finding,
/// the rescue proof bundle with every item named present or missing. It
/// restarts nobody and there is no unattended mode to configure; lane
/// episodes and the coordinator blocked check own their notices, so the
/// sweep itself only notices a coordinator transcript or liveness finding
/// the screen check could not see. Grace is 20 minutes: long enough for a
/// slow turn start and a provider retry, short enough that an hour cadence
/// bounds a dead coordinator to about eighty minutes.
const HEALTH_SWEEP_SECONDS: f64 = 3600.0;
const HEALTH_GRACE_SECONDS: f64 = 1200.0;

/// The sweep status of the designated coordinator's record (#3100).
/// A takeover whose session is over serves no queue, so it is gone, not
/// resting; a cloud record only passes through while it is running.
fn coordinator_health_status(row: &Value, live: bool) -> String {
    if row["paused"] == true {
        "paused".to_owned()
    } else if row["move_pending"] == true {
        "move-pending".to_owned()
    } else if row["agent_status"] == "taken-over" && row["takeover_needs_handback"] == true {
        "gone".to_owned()
    } else if matches!(
        row["agent_status"].as_str(),
        Some("turning-over" | "taken-over")
    ) {
        row["agent_status"].as_str().unwrap_or_default().to_owned()
    } else if row["adapter"].as_str() == Some("agentcloud") {
        // A cloud probe error proves nothing about the node: a running
        // record stays unproven, never gone. Only its lifecycle decides.
        if matches!(row["lifecycle"].as_str(), Some("running" | "starting")) {
            row["agent_status"].as_str().unwrap_or("unknown").to_owned()
        } else {
            "gone".to_owned()
        }
    } else if matches!(
        row["agent_status"].as_str(),
        Some("unknown" | "dead" | "unreachable")
    ) && !row["probe_error"].is_null()
    {
        // `dead`/`unreachable` is the headless shape of the same proof
        // the lane path already maps to gone.
        "gone".to_owned()
    } else if !live {
        "gone".to_owned()
    } else {
        row["agent_status"].as_str().unwrap_or("unknown").to_owned()
    }
}

/// One cloud lane from the bounded listing: partial is named, a failed
/// listing is unproven, and nothing here starts an episode or effect.
fn cloud_health_row(row: &Value) -> Value {
    let cloud = &row["cloud"];
    let verdict = if (row["paused"] == true
        && !matches!(
            row["lifecycle"].as_str(),
            Some("launch_failed" | "adopt_failed")
        ))
        || row["lifecycle"] == "stopped"
    {
        "idle-expected"
    } else if !matches!(row["lifecycle"].as_str(), Some("running" | "starting")) {
        // launch_failed, stopping and absent stay visible.
        if matches!(
            row["lifecycle"].as_str(),
            Some("launch_failed" | "adopt_failed")
        ) {
            "failure-typed"
        } else {
            "unproven"
        }
    } else if !row["probe_error"].is_null() || cloud.is_null() {
        "unproven"
    } else if row["agent_status"] == "working" {
        "working"
    } else if matches!(
        row["agent_status"].as_str(),
        Some("failed" | "error" | "dead")
    ) || matches!(cloud["last_outcome"].as_str(), Some("failed" | "error"))
    {
        "failure-typed"
    } else if matches!(row["agent_status"].as_str(), Some("idle" | "done")) {
        "healthy"
    } else {
        "unproven"
    };
    json!({
        "agent": row["name"], "coordinator": false, "status": row["agent_status"],
        "verdict": verdict, "cause": Value::Null, "transcript_status": "unproven",
        "turn_error": Value::Null, "queue_waiting": row["queue_waiting"],
        "lifecycle": row["lifecycle"], "profile": row["profile"],
        "model": row["effective_model"], "token": row["token"], "session_id": row["session_id"], "node": row["agentcloud"]["launch"]["node_id"],
        "harness": cloud["harness"], "last_activity_unix_ms": cloud["last_activity_unix_ms"],
        "probe_error": row["probe_error"],
        "cloud_reporting": if ["harness","status","last_activity_unix_ms","activity","last_outcome"].iter().any(|k| cloud[*k].is_null()) { "partial" } else { "listing" },
        "proof": {"typed_error": matches!(row["lifecycle"].as_str(), Some("launch_failed"|"adopt_failed")), "delivered_after_completed": false,
                  "no_completed_since": false, "grace_elapsed": false, "recheck": false},
        "decision": "cloud reporting only", "cloud": true,
        // No ordinary episode covers a cloud lane, so the watcher
        // never stamps one. The row says its finish is unproved
        // rather than implying a coverage the probe doesn't have;
        // only a terminal lifecycle, or a stop, settles it.
        "finished": if matches!(row["lifecycle"].as_str(), Some("stopping"|"stopped"|"launch_failed"|"adopt_failed")) { "lifecycle" } else { "unproved" },
        "finished_proof": "cloud lanes get no watcher episode, so their finish is unproved until somebody stops them",
    })
}

fn merge_cloud_turn(row: &mut Value, turn: &Value) {
    row["transcript_status"] = json!("readable");
    row["cloud_turn"] = turn["turn"].clone();
    row["cause"] = turn["cause"].clone();
    if matches!(turn["turn"].as_str(), Some("working")) {
        row["verdict"] = json!("working");
        row["cause"] = Value::Null;
    } else if turn["turn"] == "waiting" {
        row["verdict"] = json!("unproven");
    } else if !turn["cause"].is_null() {
        row["verdict"] = json!("failure-typed");
        row["proof"]["typed_error"] = json!(true);
    }
}

fn turnover_eligible(row: &Value) -> bool {
    row["coordinator"] == true
        && row["proof"]["recheck"] == true
        && (row["cloud"] != true || row["proof"]["typed_error"] == true)
}
fn merge_cloud_coordinator(first: &mut Value, cloud: Value) {
    first["cloud"] = json!(true);
    if matches!(
        first["status"].as_str(),
        Some("gone" | "paused" | "move-pending" | "turning-over" | "taken-over")
    ) {
        first["cloud_evidence"] = cloud;
        return;
    }
    first["verdict"] = cloud["verdict"].clone();
    first["cause"] = cloud["cause"].clone();
    first["transcript_status"] = cloud["transcript_status"].clone();
    first["proof"]["typed_error"] = cloud["proof"]["typed_error"].clone();
    first["decision"] = json!(if matches!(
        cloud["verdict"].as_str(),
        Some("failure-typed" | "delivered-no-turn" | "unreachable")
    ) {
        "dry-run: notify only; would not restart (recheck missing, unattended mode does not exist)"
    } else {
        "none"
    });
    first["cloud_evidence"] = cloud;
}
fn tail_order(rows: &mut [Value], cursor: &mut usize, designated: Option<&str>) {
    let count = rows.len().max(1);
    rows.sort_by(|a, b| a["agent"].as_str().cmp(&b["agent"].as_str()));
    rows.rotate_left(*cursor % count);
    // The designated coordinator goes first; an unresolved
    // designation pins nobody, least of all the configured sink.
    rows.sort_by_key(|r| designated.is_none() || r["agent"].as_str() != designated);
}

fn check_deadline(started: Instant, budget: Option<Duration>) -> Option<Instant> {
    budget.map(|b| started + b)
}
fn run_cloud_tails(
    rows: &mut [Value],
    cursor: &mut usize,
    designated: Option<&str>,
    deadline: Instant,
    mut fetch: impl FnMut(&str, &Value) -> Option<Result<Value>>,
) {
    tail_order(rows, cursor, designated);
    let mut budget = 2;
    let mut spent = false;
    for row in rows.iter_mut() {
        if budget == 0 || Instant::now() >= deadline {
            break;
        }
        if !matches!(row["verdict"].as_str(), Some("unproven" | "failure-typed"))
            || !matches!(row["lifecycle"].as_str(), Some("running" | "starting"))
        {
            continue;
        }
        let name = row["agent"].as_str().unwrap_or_default().to_owned();
        let Some(result) = fetch(&name, row) else {
            break;
        };
        budget -= 1;
        spent = true;
        match result {
            Ok(turn) => merge_cloud_turn(row, &turn),
            Err(e) => {
                row["cloud_fetch_error"] =
                    json!(crate::harness::transcript::TurnError::short(&e.to_string()))
            }
        }
    }
    for row in rows.iter_mut() {
        if let Some(o) = row.as_object_mut() {
            o.remove("token");
            o.remove("session_id");
        }
    }
    if spent {
        *cursor += 1;
    }
    rows.sort_by(|a, b| a["agent"].as_str().cmp(&b["agent"].as_str()));
}

fn health_row(row: &Observation, coordinator: bool, now: f64) -> Value {
    let cause = row.screen.as_deref().and_then(crate::stuck::classify);
    let transcript = row.transcript.as_ref();
    let last_end = transcript.and_then(|t| {
        t.turn_ends
            .iter()
            .map(|end| end.at)
            .fold(None, |best: Option<f64>, at| {
                Some(best.map_or(at, |b| b.max(at)))
            })
    });
    let completed = transcript.and_then(|t| {
        t.turn_ends
            .iter()
            .filter(|end| end.outcome == "completed")
            .map(|end| end.at)
            .fold(None, |best: Option<f64>, at| {
                Some(best.map_or(at, |b| b.max(at)))
            })
    });
    let prompt_at = transcript.and_then(|t| t.prompt_at);
    // A stale error a completed turn has since answered is history, and a
    // cancelled or aborted end is an end: neither pages anyone.
    let turn_error = transcript
        .and_then(|t| t.turn_error.as_ref())
        .filter(|error| completed.is_none_or(|done| error.at > done))
        .filter(|_| matches!(row.status.as_str(), "idle" | "done"));
    // A headless lane's typed failure lives in its event log (#3091
    // review), the designated coordinator's included: a standing
    // coordinator failing every turn must raise the sweep finding a
    // transcript failure raises, instead of reading unproven.
    let headless_error = row
        .headless
        .as_ref()
        .and_then(|view| view.last_error.as_ref().map(|error| (view, error)))
        .filter(|(view, _)| view.busy_since.is_none())
        .filter(|_| matches!(row.status.as_str(), "idle" | "done"));
    // Quota, capacity and refusal screens have their own episodes; only
    // rescue-typed deaths qualify here.
    let rescue_cause = cause.filter(|c| {
        matches!(
            c,
            crate::stuck::StuckCause::ContextLength
                | crate::stuck::StuckCause::ProviderFailureChain
                | crate::stuck::StuckCause::IncompleteResponse
        )
    });
    let delivered_after = match (prompt_at, last_end) {
        (Some(prompt), Some(done)) => prompt > done,
        _ => false,
    } && matches!(row.status.as_str(), "idle" | "done")
        // `turn_open` is expected here: a prompt opens the turn only an
        // end closes, so idle/done plus grace is the production signal.
        && row.screen.as_deref().is_none_or(|screen| {
            // An approval/question prompt explains the missing turn; a typed
            // failure on screen does not erase the delivered proof.
            !matches!(
                blocked_finding_for(screen, row.harness.as_deref()),
                Some((EpisodeKind::ApprovalPrompt, _))
            )
        });
    let grace = delivered_after
        && prompt_at.is_some_and(|prompt| now - prompt >= HEALTH_GRACE_SECONDS)
        && transcript
            .and_then(|t| t.last_progress_at)
            .is_none_or(|at| now - at >= HEALTH_GRACE_SECONDS);
    let working = row.status == "working";
    let verdict = if row.status == "gone" {
        "unreachable"
    } else if working {
        "working"
    } else if matches!(
        row.status.as_str(),
        "paused" | "move-pending" | "turning-over" | "taken-over"
    ) {
        "idle-expected"
    } else if rescue_cause.is_some() || turn_error.is_some() || headless_error.is_some() {
        "failure-typed"
    } else if grace {
        "delivered-no-turn"
    } else if row.screen.is_none()
        && transcript.is_none()
        && row
            .headless
            .as_ref()
            .is_none_or(|view| view.unreadable.is_some())
    {
        "unproven"
    } else if row.standing || !row.has_pending {
        "idle-expected"
    } else {
        "healthy"
    };
    json!({
        "agent": row.name,
        "coordinator": coordinator,
        "verdict": verdict,
        "status": row.status,
        "cause": cause.map(|c| c.as_str()),
        "transcript_status": if turn_error.is_some() { "turn-error" } else if transcript.is_some() { "readable" } else { "unproven" },
        "turn_error": turn_error
            .map(|e| json!({"at": e.at, "status": e.status, "kind": e.kind, "detail": crate::harness::transcript::TurnError::short(&e.detail)}))
            .or_else(|| headless_error.map(|(view, error)| json!({
                "at": view.turn_completed_at, "status": error["http_status"],
                "kind": error["class"], "error": error,
            }))),
        "headless_unreadable": row.headless.as_ref().and_then(|view| view.unreadable.clone()),
        "last_completed_turn_at": completed,
        "prompt_at": prompt_at,
        "queue_waiting": row.backlog.waiting,
        "oldest_waiting_seconds": row.backlog.oldest_waiting_seconds,
        "proof": {
            "typed_error": rescue_cause.is_some() || turn_error.is_some()
                || headless_error.is_some(),
            "delivered_after_completed": delivered_after,
            "no_completed_since": delivered_after,
            "grace_elapsed": grace,
            "recheck": false,
        },
        "decision": if matches!(verdict, "failure-typed" | "delivered-no-turn" | "unreachable") {
            "dry-run: notify only; would not restart (recheck missing, unattended mode does not exist)"
        } else { "none" },
    })
}

fn health_sweep(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    observations: &[Observation],
    control: Option<&ControlFacts>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    let routes = direct_routes(state);
    if state
        .health_sweep_at
        .is_some_and(|at| now - at < HEALTH_SWEEP_SECONDS)
    {
        return json!({"due": false, "last_at": state.health_sweep_at});
    }
    let coordinator = probe.coordinator_observation();
    let mut rows = Vec::new();
    if let Some(row) = &coordinator {
        rows.push(health_row(row, true, now));
    }
    rows.extend(observations.iter().map(|row| health_row(row, false, now)));
    for cloud in probe.cloud_health(Instant::now() + Duration::from_secs(30)) {
        if let Some(first) = rows.first_mut().filter(|r| r["agent"] == cloud["agent"]) {
            // One coordinator row, with its cloud evidence attached.
            merge_cloud_coordinator(first, cloud);
        } else {
            rows.push(cloud);
        }
    }
    // Recheck proof: the same coordinator finding five minutes later.
    // A first finding schedules that recheck instead of consuming the hour.
    let mut recheck_due = false;
    if let Some(row) = rows.first_mut().filter(|row| row["coordinator"] == true) {
        let name = row["agent"].as_str().unwrap_or_default().to_owned();
        let verdict = row["verdict"].as_str().unwrap_or_default().to_owned();
        if matches!(
            verdict.as_str(),
            "failure-typed" | "delivered-no-turn" | "unreachable"
        ) {
            if state
                .health_pending
                .get(&name)
                .is_some_and(|(was, at)| was == &verdict && now - at >= 300.0)
            {
                row["proof"]["recheck"] = json!(true);
                row["decision"] = json!("rechecked: turnover candidate; emergency recovery may act under its own guards");
            } else {
                recheck_due = true;
                if !options.check_only
                    && state
                        .health_pending
                        .get(&name)
                        .is_none_or(|(was, _)| was != &verdict)
                {
                    state.health_pending.insert(name, (verdict, now));
                }
            }
        } else if !options.check_only {
            state.health_pending.remove(&name);
            state.health_turnover_owed.remove(&name);
        }
    }
    let findings: Vec<&Value> = rows
        .iter()
        .filter(|row| {
            matches!(
                row["verdict"].as_str(),
                Some("failure-typed" | "delivered-no-turn" | "unreachable" | "unproven")
            )
        })
        .collect();
    // Only a coordinator finding the screen check could not see is noticed
    // here; lanes and screen deaths already have their episodes.
    let mut notice = Value::Null;
    if !options.check_only {
        state
            .health_notices
            .retain(|_, at| now - *at < HEALTH_SWEEP_SECONDS);
        if let Some(row) = rows.first().filter(|row| {
            row["coordinator"] == true
                && !matches!(
                    row["cause"].as_str(),
                    Some("context-length" | "provider-failure-chain" | "incomplete-response")
                )
                && matches!(
                    row["verdict"].as_str(),
                    Some("failure-typed" | "delivered-no-turn" | "unreachable")
                )
        }) {
            let name = row["agent"].as_str().unwrap_or_default().to_owned();
            if !state.health_notices.contains_key(&name) {
                let text = format!(
                    "[agentctl daemon] health sweep: {name} is {} (proof {}); \
                 dry-run only, nothing was restarted.",
                    row["verdict"].as_str().unwrap_or_default(),
                    row["proof"]
                );
                let message_id = format!("agent-watch-health-sweep-{name}-{}", now as u64);
                let jammed = BTreeSet::from([name.clone()]);
                let notice_result = tell_about_expiring(
                    &routes,
                    notifier,
                    &name,
                    &jammed,
                    &text,
                    &message_id,
                    options,
                    Some(Duration::from_secs(3600)),
                    Some(&format!("health-sweep:{name}")),
                );
                notice = match notice_result {
                    Ok(row) => {
                        state.health_notices.insert(name.clone(), now);
                        row
                    }
                    Err(error) => json!({"error": error.to_string()}),
                };
            }
        }
    }
    // Monitor wake (#3100 slice 3): off unless named; one wake per finding
    // fingerprint per six hours, a brief that forbids stop/restart/designate.
    let mut wake = Value::Null;
    if !options.check_only {
        state.health_wakes.retain(|_, at| now - *at < 21600.0);
    }
    if let Some(monitor) = &options.health_monitor {
        let monitor_ok = rows.iter().any(|r| {
            r["agent"] == monitor.as_str()
                && r["cloud"] != true
                && matches!(
                    r["verdict"].as_str(),
                    Some("working" | "idle-expected" | "healthy")
                )
        });
        let coord = rows.iter().any(|r| {
            r["coordinator"] == true
                && matches!(
                    r["verdict"].as_str(),
                    Some("failure-typed" | "delivered-no-turn" | "unreachable")
                )
        });
        let lanes = rows
            .iter()
            .filter(|r| {
                r["coordinator"] != true && r["cloud"] != true && r["verdict"] == "failure-typed"
            })
            .count();
        if monitor_ok && (coord || lanes >= 2) && !options.check_only {
            let fingerprint = findings
                .iter()
                .filter(|r| {
                    r["verdict"] != "unproven" && (r["cloud"] != true || r["coordinator"] == true)
                })
                .map(|r| r["agent"].to_string())
                .collect::<Vec<_>>()
                .join(",");
            if state
                .health_wakes
                .get(&fingerprint)
                .is_none_or(|at| now - at >= 21600.0)
            {
                let text = format!("[agentctl health monitor] Sweep findings {fingerprint}. Read status, panes and transcript tails read-only first; report to a healthy coordinator or prepare a rescue brief and stop. Do not stop, restart, designate, or answer approvals. Rows: {}", json!(findings.iter().filter(|r| r["cloud"] != true || r["coordinator"] == true).collect::<Vec<_>>()));
                wake = match notifier.notify_expiring_with_kind(
                    SendKind::WatcherNotice,
                    monitor,
                    &text,
                    &format!("agent-watch-health-monitor-{}", now as u64),
                    Some(Duration::from_secs(21600)),
                    Some("health-monitor"),
                ) {
                    Ok(row) => {
                        state.health_wakes.insert(fingerprint.clone(), now);
                        json!({"monitor": monitor, "outcome": row})
                    }
                    Err(error) => json!({"error": error.to_string()}),
                };
            }
        }
    }
    let mut turnover = Value::Null;
    if let Some(profile) = &options.health_turnover_profile {
        let owed = state.health_turnover_owed.values().next().cloned();
        if let Some(row) = rows
            .first()
            .filter(|r| turnover_eligible(r))
            .cloned()
            .or(owed.filter(turnover_eligible))
        {
            let name = row["agent"].as_str().unwrap_or_default().to_owned();
            if !options.check_only
                && state
                    .health_turnovers
                    .get(&name)
                    .is_none_or(|at| now - at >= 21600.0)
            {
                turnover = match notifier.turnover_coordinator(&name, profile, &row) {
                    Ok(value) => {
                        state.health_turnovers.insert(name.clone(), now);
                        state.health_pending.remove(&name);
                        state.health_turnover_owed.remove(&name);
                        value
                    }
                    Err(error) => {
                        state.health_turnover_owed.insert(name.clone(), row.clone());
                        json!({"error": error.to_string(), "owed": true})
                    }
                };
            }
        }
    }
    if !options.check_only {
        // A failed channel retries in five minutes, not next pass and not
        // in an hour; successful channels are stamped above and suppressed.
        state.health_sweep_at = Some(
            // A budget-cut coordinator (no row) retries too, rather than
            // consuming the hour; per-channel stamps prevent duplicates.
            if notice.get("error").is_some()
                || wake.get("error").is_some()
                || coordinator.is_none()
                || recheck_due
                || turnover.get("error").is_some()
            {
                now - HEALTH_SWEEP_SECONDS + 300.0
            } else {
                now
            },
        );
    }
    json!({
        "due": true,
        "at": now,
        "mode": "dry-run",
        "grace_seconds": HEALTH_GRACE_SECONDS,
        "rows": rows,
        "findings": findings.len(),
        // Recorded reports a finished, stopping or absent agent
        // still points at itself, by name and with the remedy. The
        // derivation nests nothing under them; this names what's left.
        "recorded_report_findings": control.map_or_else(Vec::new, finished::recorded_report_findings),
        "notice": notice,
        "monitor_wake": wake,
        "turnover": turnover,
    })
}

/// Tell the fallback (or, with none reachable, the owner) that the designated
/// coordinator itself is parked at a prompt in its TUI (#1158
/// coordinator-never-blocks): the coordinator is exempt from ordinary episodes,
/// so without this its blockage is invisible until its queue flushes hours
/// later. The notice is routed by [`DirectRoutes::route`] with the coordinator as
/// subject, so it never waits in the blocked coordinator's own queue; with no
/// agent route it raises the owner alarm. Repeats at most once per
/// `--min-notice-interval` (floored at a minute) while blocked. Returns the
/// report row, or `None` when no screen was read or nothing changed.
fn report_coordinator_blocked(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<Value> {
    let routes = direct_routes(state);
    let (coordinator, harness, screen) = probe.coordinator_screen()?;
    let Some((kind, detail)) = blocked_finding_for(&screen, harness.as_deref()) else {
        if state.coordinator_blocked_since.take().is_some() {
            state.coordinator_blocked_noticed_at = None;
            return Some(json!({"agent": coordinator, "blocked": false, "cleared": true}));
        }
        return None;
    };
    let since = *state.coordinator_blocked_since.get_or_insert(now);
    // #2421: the coordinator's own permission prompt goes through the deny
    // sweep here (it has no observation, so neither the full pass's sweep
    // nor the quick check's sees it), and is not paged while the sweep will
    // refuse it: nobody is asked to answer what agentctl refuses itself.
    if will_deny(probe, state, &coordinator, harness.as_deref(), &screen) {
        let screens = [(
            coordinator.clone(),
            screen.clone(),
            harness.clone().unwrap_or_default(),
        )];
        let denials = sweep_permission_denials(probe, notifier, state, &screens, now, options);
        if denials.iter().all(|row| row["action"] != "gave-up") {
            return Some(json!({
                "agent": coordinator,
                "blocked": true,
                "kind": kind.as_str(),
                "detail": detail,
                "since": since,
                "will_deny": true,
                "permission_denials": denials,
            }));
        }
    }
    let window = options.min_notice_interval.as_secs_f64().max(60.0);
    let due = state
        .coordinator_blocked_noticed_at
        .is_none_or(|at| now - at >= window);
    let mut row = json!({
        "agent": coordinator,
        "blocked": true,
        "kind": kind.as_str(),
        "detail": detail,
        "since": since,
        "blocked_for_seconds": (now - since).max(0.0),
    });
    if !due {
        row["reported"] = json!(true);
        return Some(row);
    }
    if options.check_only {
        row["due"] = json!(true);
        return Some(row);
    }
    let text = match kind {
        EpisodeKind::Stuck(_) => format!(
            "[agentctl daemon] {coordinator} has a typed harness failure \
             in its TUI (blocked {}): {detail}. The designated coordinator may not \
             be able to read its queue, so this notice bypasses it. Inspect its pane \
             and transcript; nothing was restarted.",
            ago(now, since)
        ),
        _ => format!(
            "[agentctl daemon] {coordinator} is waiting at a question or permission \
             prompt in its TUI (blocked {}): {detail}. The designated coordinator cannot \
             read its queue while blocked, so this notice bypasses it. Answer the prompt \
             at its pane (agentctl prompts {coordinator}; agentctl answer {coordinator} \
             --option N), or tell it over chat to ask there instead.",
            ago(now, since)
        ),
    };
    let message_id = format!(
        "agent-watch-coordinator-blocked-{coordinator}-{}",
        since as u64
    );
    let jammed = BTreeSet::from([coordinator.clone()]);
    let key = format!("coordinator-blocked:{coordinator}");
    match tell_about_expiring(
        &routes,
        notifier,
        &coordinator,
        &jammed,
        &text,
        &message_id,
        options,
        Some(Duration::from_secs_f64(window)),
        Some(&key),
    ) {
        Ok(outcome) => {
            state.coordinator_blocked_noticed_at = Some(now);
            row["reported"] = json!(true);
            row["outcome"] = outcome;
            log(format_args!(
                "coordinator {coordinator} is blocked ({detail}); told past it"
            ));
        }
        Err(error) => {
            row["error"] = json!(error.to_string());
            log(format_args!(
                "coordinator {coordinator} blocked but nobody could be told: {error}"
            ));
        }
    }
    Some(row)
}

/// An agent's permission policy, or report-only when it could not be read
/// (#2421): an unknown policy never sends a key, so it can never override a
/// `permission_prompts: "report"` it failed to read; the prompt is paged.
fn policy_or_report(
    agent: &str,
    policy: std::result::Result<crate::profiles::PermissionPolicy, String>,
) -> crate::profiles::PermissionPolicy {
    policy.unwrap_or_else(|error| {
        log(format_args!(
            "agent {agent}: permission policy unreadable ({error}); its prompts are reported, not refused"
        ));
        crate::profiles::PermissionPolicy {
            deny: false,
            source: format!("unreadable: {error}"),
            ..crate::profiles::PermissionPolicy::default()
        }
    })
}

/// Whether the deny sweep will refuse the prompt `screen` shows for `agent`
/// (#2421): recognised, the agent's policy denies, and the sweep has not
/// given up on it.
fn will_deny(
    probe: &dyn Probe,
    state: &WatchState,
    agent: &str,
    harness: Option<&str>,
    screen: &str,
) -> bool {
    crate::harness_tui::permission_denial(harness, screen).is_some()
        && probe.permission_policy(agent).deny
        && state
            .permission_denials
            .get(agent)
            .is_none_or(|entry| entry.attempts < MAX_DENY_ATTEMPTS)
}

/// The fingerprint of a recognised permission prompt: its kind, text and
/// options, so a different prompt restarts the bound.
fn denial_fingerprint(denial: &crate::harness_tui::Denial) -> String {
    let options: Vec<String> = denial
        .options
        .iter()
        .map(|option| format!("{}. {}", option.number, option.text))
        .collect();
    format!(
        "{:016x}",
        stable_hash(&format!(
            "{}\n{}\n{}",
            denial.kind,
            denial.prompt,
            options.join("\n")
        ))
    )
}

/// What the refused agent reads next (#2421): what was refused, that
/// nothing ran, and to carry on another way.
fn denial_note(agent: &str, denial: &crate::harness_tui::Denial, waited: f64) -> String {
    let waited = crate::turn_state::format_age(waited.max(0.0));
    format!(
        "[agentctl daemon] {agent}: your harness asked a person to approve a call and nobody \
         answers approval prompts for managed agents, so agentctl refused it after {waited} \
         (policy: never wait on an approval prompt; never approve one). Refused: {}. Nothing ran. \
         Do not retry the same call. Carry on another way that needs no approval (for rm: literal \
         absolute paths, or ${{VAR:?}} on every variable); if you cannot, end your turn with \
         BLOCKED: and exactly what you need.",
        denial.prompt
    )
}

/// The deny sweep (#2421 agentctl-asks-never-block), on the full pass and
/// the quick check: for each agent screen showing a permission prompt its
/// harness recogniser can refuse ([`crate::harness_tui::permission_denial`]),
/// once the same prompt has shown for the agent's `permission_deny_after_s`,
/// ask the manager to refuse it ([`Notifier::deny_permission_prompt`]; it
/// re-reads and re-recognises before every key and never selects an
/// approving option). A refused agent is queued a note saying what was
/// refused and to carry on, and its manager gets one FYI line. A prompt no
/// recogniser accepts is not touched here: the blocked-prompt notice
/// reports it as before. An agent whose policy is `report` is only listed.
fn sweep_permission_denials(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    screens: &[(String, String, String)],
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let mut rows = Vec::new();
    for (agent, screen, harness) in screens {
        let Some(denial) = crate::harness_tui::permission_denial(Some(harness.as_str()), screen)
        else {
            state.permission_denials.remove(agent);
            continue;
        };
        let fingerprint = denial_fingerprint(&denial);
        let entry = state
            .permission_denials
            .entry(agent.clone())
            .or_insert_with(|| DenialEntry {
                prompt: fingerprint.clone(),
                since: now,
                attempts: 0,
                last_attempt: None,
            });
        if entry.prompt != fingerprint {
            *entry = DenialEntry {
                prompt: fingerprint.clone(),
                since: now,
                attempts: 0,
                last_attempt: None,
            };
        }
        let since = entry.since;
        let policy = probe.permission_policy(agent);
        let mut row = json!({
            "agent": agent,
            "kind": denial.kind,
            "prompt": denial.prompt,
            "seen_for_s": (now - since).max(0.0),
            "deny_after_s": policy.deny_after_s,
        });
        if !policy.deny {
            row["action"] = json!("reported");
            row["policy"] = json!(policy.source);
            rows.push(row);
            continue;
        }
        let due_at = since + policy.deny_after_s as f64;
        if now < due_at {
            row["action"] = json!("waiting");
            row["due_in_s"] = json!(due_at - now);
            rows.push(row);
            continue;
        }
        if entry.attempts >= MAX_DENY_ATTEMPTS {
            row["action"] = json!("gave-up");
            row["attempts"] = json!(entry.attempts);
            rows.push(row);
            continue;
        }
        if entry
            .last_attempt
            .is_some_and(|at| now - at < DENY_RETRY_SECONDS)
        {
            row["action"] = json!("retry-wait");
            rows.push(row);
            continue;
        }
        if options.check_only {
            row["action"] = json!("due");
            rows.push(row);
            continue;
        }
        entry.attempts += 1;
        entry.last_attempt = Some(now);
        let attempt = entry.attempts;
        match notifier.deny_permission_prompt(agent, &denial) {
            Ok(Some(outcome)) => {
                state.permission_denials.remove(agent);
                row["action"] = json!("denied");
                row["outcome"] = json!(outcome);
                log(format_args!(
                    "agent {agent}: refused a {} after {:.0} s (never approved): {}",
                    denial.kind,
                    now - since,
                    denial.prompt
                ));
                let note_id = format!("agent-watch-deny-{agent}-{fingerprint}-{since:.0}");
                row["note"] = match notifier.notify_with_kind(
                    SendKind::WatcherNotice,
                    agent,
                    &denial_note(agent, &denial, now - since),
                    &note_id,
                ) {
                    Ok(outcome) => json!(outcome),
                    Err(error) => json!({"error": error.to_string()}),
                };
                let manager = direct_routes(state)
                    .route(agent, &BTreeSet::new(), options)
                    .unwrap_or_else(|| options.coordinator.clone());
                if manager != *agent && !manager.is_empty() {
                    let line = format!(
                        "[agentctl daemon] FYI {agent}: refused a {} after {} (never approved; nothing ran): {}",
                        denial.kind,
                        crate::turn_state::format_age((now - since).max(0.0)),
                        denial.prompt.chars().take(200).collect::<String>()
                    );
                    let fyi_id = format!("agent-watch-deny-fyi-{agent}-{fingerprint}-{since:.0}");
                    row["fyi"] = match notifier.notify_with_kind(
                        SendKind::WatcherNotice,
                        &manager,
                        &line,
                        &fyi_id,
                    ) {
                        Ok(outcome) => json!({"to": manager, "outcome": outcome}),
                        Err(error) => json!({"to": manager, "error": error.to_string()}),
                    };
                }
            }
            Ok(None) => {
                // The manager's own read saw no such prompt (it left, or the
                // two reads differ). The entry and its attempt are kept: if
                // the watcher still sees the prompt next pass the attempts
                // run out and it is paged; if it left, the next pass's
                // screen drops the entry.
                row["action"] = json!("gone");
                row["attempts"] = json!(attempt);
            }
            Err(error) => {
                row["action"] = json!("failed");
                row["attempts"] = json!(attempt);
                row["error"] = json!(error.to_string());
                log(format_args!(
                    "agent {agent}: could not refuse a {} (attempt {attempt}): {error}",
                    denial.kind
                ));
            }
        }
        rows.push(row);
    }
    rows
}

/// Page the owner in chat about every agent waiting at an owner-only hook
/// confirmation (#1784 agentctl-watch-recognise-hook-confirmation): the
/// coordinator cannot answer one, so the ordinary blocked notice is not
/// enough — a liaison pane froze for hours because nobody who could answer
/// knew. The alarm goes through the bridge's owner path ([`alarm_owner`]),
/// names the agent, its pane and the first line of the hook's reason, and
/// is rate-limited per prompt (agent + reason line) to one per window.
/// Nothing ever answers the prompt. Rows say what was found and told.
fn report_hook_confirmations(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    observations: &[Observation],
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let window = options.min_notice_interval.as_secs_f64().max(60.0);
    state
        .hook_owner_alarmed
        .retain(|_, at| now - *at < 86_400.0);
    let mut rows = Vec::new();
    for observation in observations {
        let Some(screen) = observation.screen.as_deref() else {
            continue;
        };
        let Some((_, detail)) = blocked_finding_for(screen, observation.harness.as_deref()) else {
            continue;
        };
        if !detail.to_lowercase().contains("requires confirmation") {
            continue;
        }
        let agent = observation.name.clone();
        // #2421: the deny sweep refuses it within its bound, so the owner
        // is not asked to answer it; only a prompt the sweep cannot refuse
        // (or a profile that only reports) still alarms.
        if will_deny(probe, state, &agent, observation.harness.as_deref(), screen) {
            rows.push(
                json!({"agent": agent, "blocked": true, "detail": detail, "will_deny": true}),
            );
            continue;
        }
        let pane = probe
            .agent_pane(&agent)
            .unwrap_or_else(|| "unknown pane".to_owned());
        let mut row = json!({
            "agent": agent,
            "pane": pane,
            "blocked": true,
            "detail": detail,
        });
        let key = format!("{agent}\u{1}{detail}");
        let due = state
            .hook_owner_alarmed
            .get(&key)
            .is_none_or(|at| now - at >= window);
        if !due {
            row["reported"] = json!(true);
            rows.push(row);
            continue;
        }
        if options.check_only {
            row["due"] = json!(true);
            rows.push(row);
            continue;
        }
        let text = format!(
            "[agentctl daemon] {agent} (pane {pane}) is waiting at an owner-only \
             hook confirmation: {detail}. Only you can answer this in that pane — \
             answer it there; agentctl will not answer it."
        );
        let alarm_id = format!("agent-watch-hook-{}-{:016x}", agent, {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            detail.hash(&mut hasher);
            hasher.finish()
        });
        // Record the attempt either way: a missing bridge route retries
        // after the window, not on every pass.
        state.hook_owner_alarmed.insert(key, now);
        match alarm_owner(notifier, &text, &alarm_id) {
            (true, outcome) => {
                row["reported"] = json!(true);
                row["owner_alarm"] = outcome;
                log(format_args!(
                    "agent {agent} waits at an owner-only hook confirmation ({detail}); owner alarmed"
                ));
            }
            (false, outcome) => {
                row["error"] = outcome["error"].clone();
                log(format_args!(
                    "agent {agent} waits at an owner-only hook confirmation but the owner could not be alarmed: {outcome}"
                ));
            }
        }
        rows.push(row);
    }
    rows
}

/// One pass: observe, update episodes, flush due notices, and build the report.
fn watch_agents_once(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    // A state written before batches were tracked one by one holds at most one, and a newer
    // state holds a copy of its oldest batch there.
    if let Some(batch) = state.inflight.take() {
        if !state
            .batches
            .iter()
            .any(|known| known.message_id == batch.message_id)
        {
            state.batches.push(batch);
        }
    }
    let (observations, probe_error) = match probe.observe() {
        Ok(observations) => (observations, Value::Null),
        Err(error) => (Vec::new(), json!(error.to_string())),
    };
    // Every per-agent sweep in this pass works from the CURRENT registered
    // names, read once at the start of the pass (#2222): an agent archived
    // or removed since a stale observation was taken is dropped before any
    // sweep runs, so no sweep ever runs against an unregistered name. An
    // unreadable listing filters nothing (the state pruning below follows
    // the same rule).
    let registered = probe.registered_names();
    let observations: Vec<Observation> = match &registered {
        Some(names) => observations
            .into_iter()
            .filter(|row| names.contains(&row.name))
            .collect(),
        None => observations,
    };
    let seen: Vec<String> = observations.iter().map(|row| row.name.clone()).collect();
    // An agent the pass ran out of time for keeps its memory as it was: its episodes neither
    // advance nor end, and the report says the pass was partial (#571 watch-agents-scale).
    let (unchecked, observations): (Vec<Observation>, Vec<Observation>) = observations
        .into_iter()
        .partition(|row| row.status == UNCHECKED);
    let unchecked: Vec<String> = unchecked.into_iter().map(|row| row.name).collect();
    // Paused lanes are observed so a finish can be stamped, and for
    // nothing else. Keeping them apart from the ordinary observations
    // is what holds that line: every sweep, intervention, health row,
    // and status page below reads the ordinary list alone, so a pause
    // goes on suppressing everything it always suppressed.
    let (finish_only, mut observations): (Vec<Observation>, Vec<Observation>) =
        observations.into_iter().partition(|row| row.finish_only);
    let mut episodes = Vec::new();
    let mut proofs = Vec::new();
    let mut went_idle = BTreeSet::new();
    if probe_error.is_null() {
        for observation in observations.iter().chain(&finish_only) {
            let (row, proof) = update_episode_proved(state, observation, now, options);
            if let Some(row) = row {
                episodes.push(row);
            }
            if let Some(proof) = proof {
                proofs.push(proof);
            }
            let memory = state.agents.entry(observation.name.clone()).or_default();
            if !observation.finish_only
                && memory.last_status.as_deref() == Some("working")
                && matches!(observation.status.as_str(), "idle" | "done")
            {
                went_idle.insert(observation.name.clone());
            }
            memory.last_status = Some(observation.status.clone());
        }
        // Memory for an agent missing from one pass (paused, mid-move, a listing
        // hiccup) is kept while it still owes or holds a report, so one absent
        // pass can neither drop an owed notice nor restart an episode clock.
        // Pending notices are never pruned here: recovery withdraws them, and a
        // notice about an agent that has since stopped is still true.
        // A reported finish of an agent that is gone (stopped, most often) is dropped an hour
        // after it was reported, so every child stopped after finishing does not stay in the
        // state for ever; within that hour an absent pass still cannot repeat its notice.
        state.agents.retain(|name, memory| {
            seen.contains(name)
                || state.pending.iter().any(|notice| &notice.agent == name)
                || state.pending_status.iter().any(|page| &page.agent == name)
                || memory.episode.as_ref().is_some_and(|episode| {
                    !(episode.kind == EpisodeKind::ChildDone
                        && episode.notified
                        && now - episode.notified_at.unwrap_or(episode.since)
                            > FINISHED_MEMORY_SECONDS)
                })
        });
        // An agent that is no longer registered (archived, or its record removed)
        // is terminal, whatever its persisted episode or owed notice says (#1154
        // watch-agents-archived): a recreated watcher must not replay its stale
        // pending notices or keep its episode memory. Only a successful registry
        // listing prunes; an unknown listing changes nothing.
        if let Some(registered) = &registered {
            digest_ledger::withdraw_notices(state, "agent-unregistered", now, options, |notice| {
                !registered.contains(&notice.agent)
            });
            // A pacing page goes with its recipient lane on purpose:
            // the reminder asks that lane to consolidate, and a lane
            // that no longer exists owes nobody that advice. The
            // hour key stays remembered, so no replacement follows.
            digest_ledger::withdraw_pages(state, "agent-unregistered", now, options, |page| {
                !registered.contains(&page.agent)
            });
            let live_keys: Vec<String> = state
                .pending
                .iter()
                .map(PendingNotice::key)
                .chain(state.pending_status.iter().map(PendingStatusPage::key))
                .collect();
            for batch in &mut state.batches {
                batch.keys.retain(|key| live_keys.contains(key));
            }
            state.batches.retain(|batch| !batch.keys.is_empty());
            state.agents.retain(|name, _| registered.contains(name));
            // #2421: a refusal pending for an agent that is gone is gone too.
            state
                .permission_denials
                .retain(|name, _| registered.contains(name));
        }
    }
    // Finished stamps first, from this pass's own evidence, and the
    // control view rebuilt after them. Episode recipients, pending
    // reroutes, parked holds, status pages and every notice sweep
    // below read the rebuilt view, so a lane that finished this pass
    // doesn't take this pass's notices and its reports count where
    // the transaction put them. A probe error, an unchecked lane and
    // `--check-only` stamp nothing; cloud lanes have no episode here
    // at all, which the health sweep says out loud.
    let mut control = None;
    let mut finished_stamps = Vec::new();
    if probe_error.is_null() {
        let before = probe.control_facts();
        let judged: Vec<&Observation> = observations.iter().chain(&finish_only).collect();
        finished_stamps =
            finished::stamp_and_clear(probe, &proofs, &judged, before.as_ref(), now, options);
        control = if options.check_only {
            before
        } else {
            match probe.rebuild_control_facts() {
                Some(Ok(facts)) => {
                    // A tree this pass could read is the one thing
                    // that lifts an earlier failure's guard, and it
                    // lifts before a single recipient is re-decided.
                    state.routing_blocked = None;
                    Some(facts)
                }
                Some(Err(error)) => {
                    // The stamps are durable and the tree that would
                    // route this pass couldn't be read, so the pass
                    // ends here. Routing by the pre-stamp view beside
                    // an error row is exactly what putting stamping
                    // first was meant to prevent: every notice would
                    // go to a manager who just finished. Episodes and
                    // waiting notices stand in the state the caller
                    // saves, and the guard in that same state keeps
                    // the quick check and the rest between passes from
                    // flushing them by their pre-stamp recipients
                    // minutes later. The next pass that rebuilds
                    // routes them from a tree it could actually read.
                    state.routing_blocked = Some(error.to_string());
                    finished_stamps.push(json!({
                        "outcome": "control-view-error",
                        "error": error.to_string(),
                    }));
                    return json!({
                        "schema": STATE_SCHEMA,
                        "checked_at": now,
                        "coordinator": options.coordinator,
                        "ok": false,
                        "probe_error": format!(
                            "the control view couldn't be rebuilt after this pass's finished \
                             stamps, so nothing was routed or sent: {error}"
                        ),
                        "agents": seen.len(),
                        "episodes": episodes,
                        "standing": [],
                        "scrolled": [],
                        "unchecked": unchecked,
                        "notice": {"sent": false, "reason": "the control view couldn't be rebuilt", "waiting": pending_count(state)},
                        "child_done": [],
                        "waiting": pending_count(state),
                        "delivery_waits": [],
                        "masked_processes": [],
                        "coordinator_blocked": Value::Null,
                        "hook_confirmations": [],
                        "queue_drains": [],
                        "held": [],
                        "owner_waits": [],
                        "quarantines": [],
                        "undelivered": [],
                        "draft_sweeps": [],
                        "paste_backstop": [],
                        "ladder": [],
                        "status_requests": Value::Null,
                        "team_declarations": [],
                        "team_declarations_notice": Value::Null,
                        "team_notices": [],
                        "stranded_notices": [],
                        "team_pump": Value::Null,
                        "auto_interrupts": [],
                        "hooks_trust": [],
                        "permission_denials": [],
                        "activity": [],
                        "sender_states": [],
                        "health_sweep": Value::Null,
                        "finished_stamps": finished_stamps,
                    });
                }
                None => {
                    // No registry means no stamps were written and no
                    // tree to distrust, so an old guard can't hold
                    // notices for a registry this probe doesn't have.
                    state.routing_blocked = None;
                    before
                }
            }
        };
        if let Some(facts) = &control {
            finished::apply_recipients(&mut observations, facts, options);
            // Sweeps before the recipient re-decision below read the
            // remembered route (a denial's FYI, say), so the routes
            // move now too and not only the observations. The whole
            // map stands beside the per-agent memory, because an
            // unobserved lane has a manager and no memory at all.
            state.pass_designated.clone_from(&facts.designated);
            state.pass_routes = routes_for(state, &observations, Some(facts), now, options);
            for (name, route) in &state.pass_routes.clone() {
                if let Some(memory) = state.agents.get_mut(name) {
                    memory.route.clone_from(route);
                }
            }
        }
    }
    // The auto-interrupt policy ([`AutoDeliver`]): a stuck turn with input queued behind it is
    // interrupted and the input delivered, and the coordinator is told why in a line of its own.
    let mut auto_interrupts = Vec::new();
    if probe_error.is_null() {
        for observation in &observations {
            let Some((reason, expected)) = state
                .agents
                .get(&observation.name)
                .and_then(|memory| auto_interrupt_reason(memory, observation, now, options))
            else {
                continue;
            };
            if options.check_only {
                auto_interrupts.push(json!({"agent": observation.name, "due": true, "acted": false, "reason": reason}));
                continue;
            }
            // Nothing pressed (the turn moved, ended, or showed a prompt or draft since the pass
            // looked, or the agent's lock stayed busy): no notice, and the next pass judges again.
            let outcome = match notifier.interrupt_and_deliver(&observation.name, expected) {
                Ok(Interrupt {
                    pressed: true,
                    detail,
                }) => detail,
                Ok(Interrupt { detail, .. }) => {
                    auto_interrupts.push(json!({"agent": observation.name, "due": true, "acted": false, "reason": reason, "outcome": detail}));
                    continue;
                }
                Err(error) => {
                    auto_interrupts.push(json!({"agent": observation.name, "due": true, "acted": false, "reason": reason, "outcome": error.to_string()}));
                    continue;
                }
            };
            if let Some(memory) = state.agents.get_mut(&observation.name) {
                memory.auto_interrupted_at = Some(now);
                memory.still_passes = 0;
                memory.moved_at = now;
            }
            auto_interrupts.push(json!({"agent": observation.name, "due": true, "acted": true, "reason": reason, "outcome": outcome}));
            state.pending.push(PendingNotice {
                not_before: None,
                parked_review: false,
                agent: observation.name.clone(),
                kind: EpisodeKind::AutoInterrupt,
                since: now,
                detail: format!("auto-interrupted: {reason}; {outcome}"),
                next: Vec::new(),
                recipient: None,
                redirected: false,
                redirected_from: None,
                delivery: Some(outcome),
                retry: Retry::default(),
                idle_level: None,
                due_at: Some(now),
                turn_end_at: None,
                turn_stamp: None,
            });
        }
    }
    // Muse's plugin-hooks trust dialog (#1932): a managed Muse lane of
    // this registry parked at the exact dialog is answered per policy.
    // Observations come only from this registry's records, so no other
    // registry's or unmanaged pane is ever touched.
    let mut hooks_trust = Vec::new();
    if probe_error.is_null() {
        for observation in &observations {
            if observation.harness.as_deref() != Some("muse") {
                continue;
            }
            let Some(screen) = observation.screen.as_deref() else {
                continue;
            };
            if !crate::client::muse_hooks_trust_dialog(screen) {
                continue;
            }
            if options.check_only {
                hooks_trust.push(json!({"agent": observation.name, "acted": false, "reason": "hooks trust dialog"}));
                continue;
            }
            match notifier.answer_hooks_trust(&observation.name) {
                Ok(Some(detail)) => hooks_trust
                    .push(json!({"agent": observation.name, "acted": true, "outcome": detail})),
                // Not at the dialog, or the record vanished since the
                // pass read it (archived, #2222): nothing to do, silent.
                Ok(None) => {}
                Err(error) => hooks_trust.push(
                    json!({"agent": observation.name, "acted": false, "outcome": error.to_string()}),
                ),
            }
        }
    }
    // Permission prompts are refused, never approved, once they have shown
    // for the agent's bound (#2421 agentctl-asks-never-block). Like the
    // hooks-trust sweep, only this registry's own observations are read.
    let permission_denials = if probe_error.is_null() {
        let screens: Vec<(String, String, String)> = observations
            .iter()
            .filter_map(|observation| {
                Some((
                    observation.name.clone(),
                    observation.screen.clone()?,
                    observation.harness.clone()?,
                ))
            })
            .collect();
        sweep_permission_denials(probe, notifier, state, &screens, now, options)
    } else {
        Vec::new()
    };
    // Whom to tell is decided again each pass from the latest observation, so a notice still
    // waiting does not go to a manager that has since stopped, paused, lost the agent, or
    // stopped taking notices.
    let in_flight: Vec<String> = state
        .batches
        .iter()
        .flat_map(|batch| batch.keys.iter().cloned())
        .collect();
    let routes: BTreeMap<String, Option<String>> = if probe_error.is_null() {
        routes_for(state, &observations, control.as_ref(), now, options)
    } else {
        BTreeMap::new()
    };
    if probe_error.is_null() {
        state.pass_routes.clone_from(&routes);
        if let Some(facts) = &control {
            state.pass_designated.clone_from(&facts.designated);
        }
    }
    for (name, route) in &routes {
        if let Some(memory) = state.agents.get_mut(name) {
            memory.route.clone_from(route);
        }
    }
    for notice in &mut state.pending {
        // An auto-interrupt is the coordinator's news, whoever manages the agent.
        // A notice in a batch already formed keeps that batch's
        // recipient and message ID, because a copy may already stand
        // in a queue under it; that window is priced, and this loop
        // is about everything unbatched.
        if notice.kind == EpisodeKind::AutoInterrupt || in_flight.contains(&notice.key()) {
            continue;
        }
        let Some(route) = routes.get(&notice.agent) else {
            continue;
        };
        if notice.redirected {
            // The sink took this notice when a manager's batch
            // couldn't. While the tree still names that manager, or
            // names nobody the sink doesn't already cover, the
            // notice stays where it is rather than looping; a tree
            // that now names anyone else moves it there, which is
            // the case a finished manager leaves behind. Older
            // state names no origin, so it keeps the sink.
            if let (Some(from), Some(manager)) = (&notice.redirected_from, route) {
                if manager != from {
                    notice.recipient = Some(manager.clone());
                    notice.redirected = false;
                    notice.redirected_from = None;
                }
            }
            continue;
        }
        notice.recipient = route.clone();
    }
    // Parked holds refresh beside the recipients just re-decided, from
    // the same rebuilt view. Notices made later this pass by the
    // sweeps below are direct sends with their own routing, and every
    // episode notice was in `pending` by now, the auto-interrupt line
    // included. A status page isn't an episode notice and carries no
    // hold of its own.
    finished::refresh_parked_holds(state, control.as_ref(), &in_flight, now, options);
    // A recipient's last send matters only while it can still rate-limit the next one.
    let window = options.min_notice_interval.as_secs_f64();
    state.last_notice_by.retain(|_, at| now - *at < window);
    // First, at watcher rank: the other notices wait for the coordinator's lock like any
    // ordinary sender, so behind a jam on the coordinator they would hold this one up.
    let delivery_waits = report_delivery_jams(probe, notifier, state, now, options);
    let masked_processes = if probe_error.is_null() {
        report_masked_processes(probe, notifier, state, now, options)
    } else {
        Vec::new()
    };
    // The coordinator's own blocked prompt, told past it at once (#1158): it is
    // exempt from episodes, so this dedicated check is its only alert.
    let coordinator_blocked = if probe_error.is_null() {
        report_coordinator_blocked(probe, notifier, state, now, options)
    } else {
        None
    };
    let health = if probe_error.is_null() {
        health_sweep(
            probe,
            notifier,
            state,
            &observations,
            control.as_ref(),
            now,
            options,
        )
    } else {
        Value::Null
    };
    // An owner-only hook confirmation pages the owner in chat at once
    // (#1784): the coordinator cannot answer it, so its blocked notice
    // alone left the pane frozen for hours.
    let hook_confirmations = if probe_error.is_null() {
        report_hook_confirmations(probe, notifier, state, &observations, now, options)
    } else {
        Vec::new()
    };
    // Queued prompts are typed here, not parked (#804): this pass drains every
    // interactive agent's queue, and a remainder past the stale threshold keeps
    // the pass not-ok with the agent and the oldest prompt's age named. So does
    // a claim past the inflight bound, or one the pass couldn't judge (#1434),
    // while a young live claim is ordinary concurrent delivery and stays ok.
    // A queued tier0 copy must still be true before this pass
    // drains anything (#3131).
    if probe_error.is_null() {
        tier0::revalidate(state, notifier, &observations, options);
    }
    let mut queue_drains = if probe_error.is_null() {
        probe.drain_queues(
            options.queue_stale,
            options.check_only,
            (now * 1000.0) as u64,
            watch_agents_state_dir(&options.state_dir).map(Arc::from),
        )
    } else {
        Vec::new()
    };
    let held = report_held_queues(probe, notifier, state, &mut queue_drains, now, options);
    let owner_waits = report_waiting_owner_prompts(probe, notifier, state, now, options);
    // Bridges next (#3059), so queue cover and jammed agents are
    // current, and even when the agent probe failed: bridge state
    // does not need Herdr. Notify only.
    let blocked_coordinator = coordinator_blocked
        .as_ref()
        .filter(|row| row["blocked"] == true)
        .and_then(|row| row["agent"].as_str().map(str::to_owned));
    let bridge_alerts = bridge_alerts::report_bridge_alerts(
        probe,
        notifier,
        state,
        &owner_waits,
        blocked_coordinator.as_deref(),
        now,
        options,
    );
    let quarantines = report_quarantines(probe, notifier, state, now, options);
    let undelivered = report_undelivered(probe, notifier, state, now, options);
    let sender_states = report_sender_states(probe, notifier, state, now, options);
    // Idle sweep (#731 agentctl-paste-tail-flush): submit a draft of ours
    // that has sat unsent in an idle agent's editor, on this pass's own
    // screens so no second read is needed.
    let draft_sweeps = sweep_editor_drafts(
        probe,
        notifier,
        state,
        observations
            .iter()
            .filter_map(|row| {
                row.screen.clone().map(|screen| {
                    (
                        row.name.clone(),
                        screen,
                        row.harness.clone().unwrap_or_default(),
                    )
                })
            })
            .collect(),
        now,
        options,
    );
    // Harness-agnostic backstop (#1560), the primary stuck-paste path, on
    // the same screens; the per-harness sweep above is its refinement, so
    // an agent it just flushed is recorded here but not pressed again.
    let flushed_agents: BTreeSet<String> = draft_sweeps
        .iter()
        .filter(|row| row["action"] == "flushed")
        .filter_map(|row| row["agent"].as_str().map(str::to_owned))
        .collect();
    let paste_backstop = sweep_paste_backstop(
        probe,
        notifier,
        state,
        observations
            .iter()
            .filter_map(|row| {
                row.screen.clone().map(|screen| {
                    (
                        row.name.clone(),
                        screen,
                        row.harness.clone().unwrap_or_default(),
                    )
                })
            })
            .collect(),
        &flushed_agents,
        now,
        options,
    );
    let ladder = run_recovery_ladder(probe, notifier, state, &observations, now, options);
    let mut status_requests =
        report_status_requests(probe, notifier, state, &went_idle, now, options);
    // Agent-teams health (#721): declaration red flags, undeliverable notices, and the
    // outbox pump. A failed probe pass says nothing about declarations, so their state is
    // left as it was.
    let (team_flags, team_flags_notice) = if probe_error.is_null() {
        teams::report_team_declarations(probe, notifier, state, now, options)
    } else {
        (Vec::new(), Value::Null)
    };
    let team_notices = teams::report_team_notices(probe, notifier, now, options);
    let stranded_notices = teams::report_stranded_notices(probe, notifier, now, options);
    let team_pump = teams::drive_team_pump(probe, notifier, state, now, options);
    // Pacing reminders ride the existing digest (#3131). The drains
    // above wrote them under this same resolved state directory, so
    // writer and reader cannot point at different roots.
    if !options.check_only {
        if let Some(directory) = watch_agents_state_dir(&options.state_dir) {
            ingest_pacing_reminders(state, &directory, now);
        }
    }
    // Finishes are re-judged after the drain, never flushed on the
    // observation alone: this pass may have typed real work into a
    // lane it judged finished minutes earlier, and a headless
    // wrapper may have delivered work during the pass without the
    // drain touching its queue at all. Flushing first would only
    // make the stale line true at send time and false by the time
    // its recipient reads it, beside a stamp the transaction
    // cancelled for exactly that work. The queues' documents in
    // every phase prove which lanes got work, so those finishes (and
    // any undelivered-queue alarm beside them) are withdrawn here,
    // after every sweep that can deliver and before anything sends.
    finished::withdraw_finishes_superseded_by_work(probe, state, now, options);
    let finishes: Vec<PendingNotice> = state
        .pending
        .iter()
        .filter(|notice| notice.kind == EpisodeKind::ChildDone)
        .cloned()
        .collect();
    let (notice, sent) = flush_notices(state, notifier, now, options);
    let child_done = child_done_rows(state, &finishes, &sent, now);
    finish_status_rows(&mut status_requests, &sent);
    // The episode rows were made before this pass's sends: `reported` means delivered, so it is
    // read again now, and `owed` names a notice made but still waiting to be queued.
    for row in &mut episodes {
        let (Some(agent), Some(kind)) = (row["agent"].as_str(), row["kind"].as_str()) else {
            continue;
        };
        let agent = agent.to_owned();
        if let Some(episode) = state
            .agents
            .get(&agent)
            .and_then(|memory| memory.episode.as_ref())
            .filter(|episode| episode.kind.as_str() == kind)
        {
            row["reported"] = json!(episode.notified);
            row["owed"] = json!(owes_notice(state, &agent, episode.kind));
        }
        if row["undelivered"].is_object() {
            match state
                .agents
                .get(&agent)
                .and_then(|memory| memory.undelivered.as_ref())
            {
                Some(undelivered) => {
                    row["undelivered"]["reported"] = json!(undelivered.notified);
                    row["undelivered"]["owed"] =
                        json!(owes_notice(state, &agent, EpisodeKind::Stalled));
                }
                // Work delivered during the pass ended it; the row
                // shouldn't keep alarming about a queue that moved.
                None => row["undelivered"] = Value::Null,
            }
        }
    }
    // Agents whose view is scrolled up cannot be judged stalled or idle; say which, and do
    // not call the pass ok, so a quiet report is not read as a clean bill.
    let scrolled: Vec<Value> = observations
        .iter()
        .filter_map(|row| {
            let below = row.screen.as_deref().and_then(scrolled_below)?;
            Some(json!({"agent": row.name, "new_messages": below}))
        })
        .collect();
    let mut report = json!({
        "schema": STATE_SCHEMA,
        "checked_at": now,
        "coordinator": options.coordinator,
        "ok": probe_error.is_null()
            && team_flags.iter().all(|flag| flag["severity"] != "error")
            && scrolled.is_empty()
            && unchecked.is_empty()
            && owner_waits.iter().all(|row| row["stuck"] != true)
            && queue_drains.iter().all(queue_drain_row_ok)
            && episodes.iter().all(|row| {
                // A finished child is news for its coordinator, not a fault in the team.
                // A queue its wrapper hasn't delivered beside that finish is a fault.
                row["undelivered"]["due"] != true
                    && (row["kind"] == EpisodeKind::ChildDone.as_str()
                        || (row["reported"] != true && row["due"] != true))
            })
            && coordinator_blocked
                .as_ref()
                .is_none_or(|row| row["blocked"] != true)
            && hook_confirmations
                .iter()
                .all(|row| row["blocked"] != true || row["reported"] == true)
            && bridge_alerts.as_ref().is_none_or(|(_, ok)| *ok),
        "probe_error": probe_error,
        "agents": seen.len(),
        "episodes": episodes,
        "standing": observations
            .iter()
            .filter(|row| is_standing(row, options))
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        "scrolled": scrolled,
        "unchecked": unchecked,
        "notice": notice,
        "child_done": child_done,
        "waiting": pending_count(state),
        "delivery_waits": delivery_waits,
        "masked_processes": masked_processes,
        "coordinator_blocked": coordinator_blocked,
        "hook_confirmations": hook_confirmations,
        "queue_drains": queue_drains,
        "held": held,
        "owner_waits": owner_waits,
        "quarantines": quarantines,
        "undelivered": undelivered,
        "draft_sweeps": draft_sweeps,
        "paste_backstop": paste_backstop,
        "ladder": ladder,
        "status_requests": status_requests,
        "team_declarations": team_flags,
        "team_declarations_notice": team_flags_notice,
        "team_notices": team_notices,
        "stranded_notices": stranded_notices,
        "team_pump": team_pump,
        "auto_interrupts": auto_interrupts,
        "hooks_trust": hooks_trust,
        "permission_denials": permission_denials,
        "activity": observations
            .iter()
            .map(|row| {
                let memory = state.agents.get(&row.name);
                json!({
                    "agent": row.name,
                    "harness": row.harness,
                    "transcript": row.transcript,
                    "still_passes": memory.map_or(0, |memory| memory.still_passes),
                    "still_seconds": memory.map(|memory| (now - memory.moved_at).max(0.0)),
                })
            })
            .collect::<Vec<_>>(),
    });
    if let Some((bridge_alerts, _)) = bridge_alerts {
        report["bridge_alerts"] = bridge_alerts;
    }
    report["sender_states"] = json!(sender_states);
    report["health_sweep"] = health;
    if !finished_stamps.is_empty() {
        report["finished_stamps"] = json!(finished_stamps);
    }
    if let Some(facts) = &control {
        report["designation"] = finished::designation_row(facts, options);
    }
    report
}

/// The quick check between full passes (#675 watch-blocked-fast-alerts): read only the visible
/// rows of the agents the last pass read screens for, and start an episode for each that shows
/// a blocked agent ([`EpisodeKind::is_blocked`], read through [`blocked_finding`]), unless a
/// full pass already found it blocked or stopped by a typed failure (it read more of the screen).
/// A notice that is due (at once with a zero threshold, or since, for an episode already begun)
/// is owed to the recipient the last pass chose and sent now, past the rate limit; batches
/// waiting to retry are tried too. Screen hashes and every other clock are left alone: the next full pass judges
/// stalls, idleness and finishes as before, and finds the episode already begun. Returns a
/// report row, or `None` when nothing was found and nothing sent.
fn check_blocked(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<Value> {
    let mut found = Vec::new();
    let visible = probe.visible_screens();
    // Each agent's harness, read from its record once for the blocked
    // loop and the sweeps below (#2436): only a Muse or unknown pane can
    // be at the peer dialog. A record that cannot be read names no
    // harness (empty), so the strict peer shape still guards it.
    let editor_screens: Vec<(String, String, String)> = visible
        .iter()
        .map(|(name, screen)| {
            (
                name.clone(),
                screen.clone(),
                probe.agent_harness(name).unwrap_or_default(),
            )
        })
        .collect();
    for (name, screen, harness) in &editor_screens {
        let Some((kind, detail)) =
            blocked_finding(screen, Some(harness)).filter(|(kind, _)| kind.is_blocked())
        else {
            continue;
        };
        let Some(memory) = state.agents.get(name) else {
            continue;
        };
        let route = memory.route.clone();
        let (since, due) = match memory.episode.clone() {
            // Begun already (by a full pass or an earlier quick check): only a notice that came
            // due since, and is neither sent nor owed, is new.
            Some(episode) if episode.kind == kind => {
                if episode.notified
                    || owes_notice(state, name, kind)
                    || now - episode.since < episode_window(&episode, options)
                {
                    continue;
                }
                (episode.since, true)
            }
            // A full pass read more of the screen than these rows: a typed failure or a blocked
            // condition it found stands.
            Some(episode)
                if episode.kind.is_blocked() || matches!(episode.kind, EpisodeKind::Stuck(_)) =>
            {
                continue;
            }
            other => {
                if let Some(cleared) = other {
                    withdraw_pending(state, name, &cleared, now, options);
                }
                let episode = Episode {
                    kind,
                    since: now,
                    notified: false,
                    notified_at: None,
                    turn: None,
                    turn_stamp: None,
                    window: None,
                };
                let due = episode_window(&episode, options) <= 0.0;
                if let Some(memory) = state.agents.get_mut(name) {
                    memory.episode = Some(episode);
                }
                (now, due)
            }
        };
        if due && !owes_notice(state, name, kind) {
            state.pending.push(PendingNotice {
                not_before: None,
                parked_review: false,
                agent: name.clone(),
                kind,
                since,
                detail: detail.clone(),
                next: Vec::new(),
                recipient: route,
                redirected: false,
                redirected_from: None,
                delivery: None,
                retry: Retry::default(),
                idle_level: None,
                due_at: Some(now),
                turn_end_at: None,
                turn_stamp: None,
            });
        }
        found.push(json!({"agent": name, "kind": kind.as_str(), "detail": detail, "due": due}));
    }
    // The draft sweep runs on the quick check too (#731
    // agentctl-paste-tail-flush), on the screens just read.
    // The deny sweep runs on the quick check too (#2421), so a prompt is
    // refused within one quick-check interval of its bound.
    // Only the designated coordinator's own check owns its prompt;
    // with nobody designated, every screened lane is swept here.
    let coordinator = probe.designated_coordinator();
    let swept: Vec<(String, String, String)> = editor_screens
        .iter()
        .filter(|(name, ..)| Some(name) != coordinator.as_ref())
        .cloned()
        .collect();
    let permission_denials = sweep_permission_denials(probe, notifier, state, &swept, now, options);
    let draft_sweeps =
        sweep_editor_drafts(probe, notifier, state, editor_screens.clone(), now, options);
    // The general backstop runs on the quick check too (#1560), on the
    // same screens; an agent the sweep just flushed is not pressed again.
    let flushed_agents: BTreeSet<String> = draft_sweeps
        .iter()
        .filter(|row| row["action"] == "flushed")
        .filter_map(|row| row["agent"].as_str().map(str::to_owned))
        .collect();
    let paste_backstop = sweep_paste_backstop(
        probe,
        notifier,
        state,
        editor_screens,
        &flushed_agents,
        now,
        options,
    );
    // The coordinator has no episode memory here either: its dedicated check
    // runs on the quick cadence too, so its prompt pages within minutes (#1158).
    let coordinator_blocked = report_coordinator_blocked(probe, notifier, state, now, options);
    let retry_due = state.batches.iter().any(|batch| !batch.retry.waiting(now));
    if found.is_empty()
        && draft_sweeps.is_empty()
        && paste_backstop.is_empty()
        && !retry_due
        && coordinator_blocked.is_none()
        && permission_denials
            .iter()
            .all(|row| row["action"] == "waiting")
    {
        return None;
    }
    let (notice, _) = flush_notices(state, notifier, now, options);
    Some(json!({"checked_at": now, "found": found, "notice": notice,
                "coordinator_blocked": coordinator_blocked,
                "permission_denials": permission_denials,
                "paste_backstop": paste_backstop,
                "draft_sweeps": draft_sweeps}))
}

/// Report, once per jam, each agent whose senders have waited for its lifecycle lock longer
/// than `--delivery-wait-minutes`: every managed send holds that lock until its delivery is
/// confirmed, so a slow or busy agent makes every message to it wait in turn, and the senders
/// only look idle (#556 chat-delivery-latency). The notice goes to the coordinator as a priority
/// sender, because it may be about the coordinator's own lock. A jam lasts while any sender has
/// waited past the threshold, whichever sender that is, so fifteen senders queued behind one
/// another make one notice, not fifteen; it ends in the first pass that finds none. Returns
/// every agent with waiters, for the pass report.
fn report_delivery_jams(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    if options.delivery_wait.is_zero() {
        state.jams_reported.clear();
        return Vec::new();
    }
    let waits = probe.delivery_waits();
    let threshold = options.delivery_wait.as_secs_f64();
    // A jammed agent's queue is no place for a notice about any jam (#844 watch-notice-route).
    let jammed: BTreeSet<String> = waits
        .iter()
        .filter(|(_, report)| crate::lock_wait::longest_wait(report) >= threshold)
        .map(|(agent, _)| agent.clone())
        .collect();
    let mut rows = Vec::new();
    let mut still_jammed = BTreeMap::new();
    for (agent, report) in &waits {
        let longest = crate::lock_wait::longest_wait(report);
        let Some(sentence) = crate::lock_wait::describe(agent, report) else {
            continue;
        };
        let mut row = json!({"agent": agent, "longest_wait_seconds": longest, "detail": sentence});
        if longest >= threshold {
            if let Some(reported_at) = state.jams_reported.get(agent).copied() {
                still_jammed.insert(agent.clone(), reported_at);
                row["reported"] = json!(true);
            } else if options.check_only {
                row["due"] = json!(true);
            } else {
                let text = format!(
                    "[agentctl daemon] deliveries to {agent} are waiting: {sentence}. Every \
                     managed send holds that lock until its delivery is confirmed, so these \
                     messages are typed one at a time; a chat bridge's requests go first. \
                     `agentctl chat status --registry REGISTRY --bridge-state DIR` shows which \
                     chat requests are caught in it."
                );
                let message_id = format!("agent-watch-jam-{agent}-{}", now as u64);
                let supersede_key = format!("jam:{agent}");
                match tell_about_expiring(
                    &routes,
                    notifier,
                    agent,
                    &jammed,
                    &text,
                    &message_id,
                    options,
                    Some(NOTICE_TTL),
                    Some(&supersede_key),
                ) {
                    Ok(outcome) => {
                        still_jammed.insert(agent.clone(), now);
                        row["reported"] = json!(true);
                        row["outcome"] = outcome;
                    }
                    Err(error) => row["error"] = json!(error.to_string()),
                }
            }
        }
        rows.push(row);
    }
    state.jams_reported = still_jammed;
    rows
}

/// The systemd scope (or slice) unit naming a process's session scope:
/// the last cgroup path component, for example `run-p123-i456.scope`.
fn proc_scope(pid: &u64) -> Option<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    text.lines()
        .filter_map(|line| line.rsplit('/').next())
        .find(|part| part.ends_with(".scope") || part.ends_with(".slice"))
        .map(str::to_owned)
}

/// (pid, parent pid, start ticks) from `/proc/PID/stat`, parsed after
/// the last `)` so a command name with spaces cannot shift the fields.
fn proc_lineage(pid: &str) -> Option<(u64, u64, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let pid_num: u64 = pid.parse().ok()?;
    let after = text.rsplit(')').next()?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    // fields[0] is state (stat field 3); ppid is field 4, starttime field 22.
    let ppid: u64 = fields.get(1)?.parse().ok()?;
    let started: u64 = fields.get(19)?.parse().ok()?;
    Some((pid_num, ppid, started))
}

/// Every process in the session scope rooted at `roots` (the harness
/// process and its whole descendant tree, MCP servers and build daemons
/// included) whose working directory is under a masked path (#2163).
fn session_masked_processes(agent: &str, roots: &[u64], masked: &[String]) -> Vec<MaskedProcess> {
    if roots.is_empty() || masked.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut lineage: Vec<(u64, u64, u64)> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().and_then(proc_lineage))
        .collect();
    lineage.sort_unstable();
    let mut children: std::collections::BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut started: std::collections::BTreeMap<u64, u64> = BTreeMap::new();
    for (pid, ppid, start) in &lineage {
        children.entry(*ppid).or_default().push(*pid);
        started.insert(*pid, *start);
    }
    // Session scope is the process tree PLUS the cgroup scope of each
    // root (#2163): harness sandboxes run their servers and daemons in
    // a systemd scope under the harness process, and a daemonised child
    // that reparents out of the tree stays in that scope.
    let scopes: BTreeSet<String> = roots.iter().filter_map(proc_scope).collect();
    let mut in_scope: Vec<u64> = lineage
        .iter()
        .map(|(pid, _, _)| *pid)
        .filter(|pid| proc_scope(pid).is_some_and(|scope| scopes.contains(&scope)))
        .collect();
    let mut hits = Vec::new();
    let mut stack: Vec<u64> = roots.to_vec();
    stack.append(&mut in_scope);
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids.iter().copied());
        }
        let Ok(cwd) = fs::read_link(format!("/proc/{pid}/cwd")) else {
            continue;
        };
        if let Some(masked_path) = masked
            .iter()
            .find(|entry| crate::masked::path_is_masked(&cwd, std::slice::from_ref(*entry)))
        {
            hits.push(MaskedProcess {
                agent: agent.to_owned(),
                pid,
                started: started.get(&pid).copied().unwrap_or_default(),
                cwd: cwd.display().to_string(),
                masked_path: masked_path.clone(),
            });
        }
    }
    hits
}

/// Report, once per process, each process in a managed session's scope
/// whose working directory is under one of that session's masked paths
/// (#2163 interim watch guard): MCP server children and build daemons
/// count, not only the seat's own commands. The notice goes to the
/// coordinator; a masked agent's own queue is no place for it (#844), so
/// it is told about other agents, never routed into the masked session.
fn report_masked_processes(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    let hits = probe.masked_processes();
    let mut rows = Vec::new();
    let mut still_present = BTreeMap::new();
    for hit in &hits {
        let key = format!("{}/{}/{}", hit.agent, hit.pid, hit.started);
        let mut row = json!({
            "agent": hit.agent, "pid": hit.pid, "started": hit.started,
            "cwd": hit.cwd, "masked_path": hit.masked_path,
        });
        if let Some(reported_at) = state.masked_reported.get(&key).copied() {
            still_present.insert(key, reported_at);
            row["reported"] = json!(true);
        } else if options.check_only {
            row["due"] = json!(true);
            still_present.insert(key, now);
        } else {
            let text = format!(
                "[agentctl daemon] process {} of agent {} is working inside a masked path:                  its working directory {} is under {}. Masking is not enabled for this session yet,                  so this is the interim guard (#2163): stop that process or move the session's work                  out of the masked path.",
                hit.pid, hit.agent, hit.cwd, hit.masked_path
            );
            let message_id = format!(
                "agent-watch-masked-{}-{}-{}",
                hit.agent, hit.pid, hit.started
            );
            let no_route: BTreeSet<String> = BTreeSet::new();
            match tell_about_expiring(
                &routes,
                notifier,
                &hit.agent,
                &no_route,
                &text,
                &message_id,
                options,
                Some(NOTICE_TTL),
                None,
            ) {
                Ok(outcome) => {
                    still_present.insert(key, now);
                    row["reported"] = json!(true);
                    row["outcome"] = outcome;
                }
                Err(error) => row["error"] = json!(error.to_string()),
            }
        }
        rows.push(row);
    }
    state.masked_reported = still_present;
    rows
}

/// One agent's owner-stuck notice episode (#840 watch-notice-backoff, #844 watch-notice-route).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct OwnerStuckEpisode {
    /// The kind of reason the notices gave (`owner_alarm::reason_kind`); a change restarts the
    /// backoff.
    kind: String,
    /// Notices sent in this episode at the current kind.
    step: u32,
    /// When the last notice was queued (Unix seconds).
    last_at: f64,
    /// When the next notice is due (Unix seconds).
    next_at: f64,
    /// The live notice's queue message ID, withdrawn when a repeat replaces it or the episode
    /// ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    /// Whose queue the live notice waits in; absent in a state written before #844, when it was
    /// always the coordinator's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<String>,
    /// The episode's one owner alarm was raised (no agent could be told).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    alarmed: bool,
}

/// Report each agent whose owner (chat-bridge) requests have waited undelivered in its queue
/// longer than `--owner-stuck-minutes`, with how many, since when, and the reason the last
/// attempt gave (#720 agentctl-muse-stale-draft). A request that waits only because its agent is
/// busy is no fault and is not counted; behind a draft in the agent's editor, for one, every
/// delivery is refused while the agent can look busy all the while, so nothing else would say so.
///
/// One notice per episode (#844 watch-notice-route), and never into the stuck agent's own queue:
/// it follows the role walk up the managers, then the configured sink and each `--notice-fallback`, skipping the agent itself
/// and any agent whose own owner requests are stuck this pass ([`DirectRoutes::route`]). Repeats back
/// off (#840 watch-notice-backoff, the schedule of the chat bridge's owner alarm, #830): after
/// 1, 3, 6 and 12 thresholds, then every 36, restarting at one threshold after the last notice
/// when the kind of reason changes. Each repeat replaces the live copy: it withdraws it first,
/// and while that copy is being typed (or cannot be withdrawn) no second copy is queued beside
/// it. With no agent to tell, the notice is logged and one owner alarm is raised for the
/// episode. An episode ends when the requests are delivered; its live notice is withdrawn then.
/// Notices go at watcher rank. Returns a row for every agent with an owner request
/// waiting, for the pass report.
fn report_waiting_owner_prompts(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    use crate::chat_service::owner_alarm::{reason_kind, waiting_on_busy_agent, BACKOFF};
    if options.owner_stuck.is_zero() {
        state.owner_stuck_reported.clear();
        state.owner_stuck_backoff.clear();
        return Vec::new();
    }
    let threshold = options.owner_stuck.as_secs_f64();
    let is_stuck = |prompt: &WaitingOwnerPrompt| {
        now - prompt.queued_at >= threshold && !waiting_on_busy_agent(prompt.reason.as_deref())
    };
    let mut by_agent: BTreeMap<String, Vec<WaitingOwnerPrompt>> = BTreeMap::new();
    for prompt in probe.waiting_owner_prompts() {
        by_agent
            .entry(prompt.agent.clone())
            .or_default()
            .push(prompt);
    }
    // No agent whose own queue is stuck this pass can be told about another's.
    let jammed: BTreeSet<String> = by_agent
        .iter()
        .filter(|(_, prompts)| prompts.iter().any(&is_stuck))
        .map(|(agent, _)| agent.clone())
        .collect();
    let mut rows = Vec::new();
    let mut still = BTreeMap::new();
    let mut episodes = BTreeMap::new();
    for (agent, mut prompts) in by_agent {
        prompts.sort_by(|left, right| left.queued_at.total_cmp(&right.queued_at));
        let oldest = (now - prompts[0].queued_at).max(0.0);
        let stuck: Vec<&WaitingOwnerPrompt> =
            prompts.iter().filter(|prompt| is_stuck(prompt)).collect();
        let mut row = json!({"agent": agent, "waiting": prompts.len(),
                             "oldest_seconds": oldest, "stuck": !stuck.is_empty()});
        if stuck.is_empty() {
            rows.push(row);
            continue;
        }
        let reason = stuck
            .iter()
            .find_map(|prompt| prompt.reason.as_deref())
            .unwrap_or("no attempt has recorded why");
        row["reason"] = json!(reason);
        let kind = reason_kind(reason, false);
        // The episode as it stands: a changed kind of reason restarts the backoff, one
        // threshold after the last notice.
        let episode = state
            .owner_stuck_backoff
            .get(&agent)
            .cloned()
            .or_else(|| {
                // A state written by an older build knows only when it last told.
                state
                    .owner_stuck_reported
                    .get(&agent)
                    .map(|at| OwnerStuckEpisode {
                        kind: kind.to_owned(),
                        step: 1,
                        last_at: *at,
                        next_at: at + threshold,
                        ..OwnerStuckEpisode::default()
                    })
            })
            .map(|mut episode| {
                if episode.kind != kind {
                    episode.kind = kind.to_owned();
                    episode.step = 0;
                    episode.alarmed = false;
                    episode.next_at = episode.last_at + threshold;
                }
                episode
            });
        let route = routes.route(&agent, &jammed, options);
        row["notice_to"] = json!(route.as_deref().unwrap_or("owner alarm"));
        // Without an agent to tell, the episode raises one owner alarm; a failed one is retried
        // on the backoff.
        let due = match &episode {
            None => true,
            Some(episode) if route.is_none() && episode.alarmed => false,
            Some(episode) => now >= episode.next_at,
        };
        let keep = |still: &mut BTreeMap<String, f64>,
                    episodes: &mut BTreeMap<String, OwnerStuckEpisode>,
                    episode: Option<OwnerStuckEpisode>| {
            if let Some(episode) = episode {
                still.insert(agent.clone(), episode.last_at);
                episodes.insert(agent.clone(), episode);
            }
        };
        if !due {
            if let Some(episode) = &episode {
                if !episode.alarmed || route.is_some() {
                    row["next_notice_in_seconds"] = json!((episode.next_at - now).max(0.0).round());
                }
            }
            keep(&mut still, &mut episodes, episode);
            row["reported"] = json!(true);
            rows.push(row);
            continue;
        }
        if options.check_only {
            row["due"] = json!(true);
            keep(&mut still, &mut episodes, episode);
            rows.push(row);
            continue;
        }
        // Replace, never append: the live copy is withdrawn first, and while it is being typed,
        // or cannot be withdrawn, no second copy is queued beside it.
        if let Some(previous) = episode
            .as_ref()
            .and_then(|episode| episode.message_id.as_deref())
        {
            let holder = episode
                .as_ref()
                .and_then(|episode| episode.recipient.as_deref())
                .unwrap_or(&options.coordinator);
            match notifier.withdraw(holder, previous) {
                Ok(outcome) if outcome == "inflight" => {
                    row["held_back"] = json!({"message_id": previous, "outcome": outcome});
                    keep(&mut still, &mut episodes, episode);
                    row["reported"] = json!(true);
                    rows.push(row);
                    continue;
                }
                Ok(outcome) => {
                    row["replaced"] = json!({"message_id": previous, "outcome": outcome});
                }
                Err(error) => {
                    row["replace_error"] = json!(error.to_string());
                    keep(&mut still, &mut episodes, episode);
                    row["reported"] = json!(true);
                    rows.push(row);
                    continue;
                }
            }
        }
        let step = episode.as_ref().map_or(0, |episode| episode.step) + 1;
        let wait = threshold * BACKOFF[(step as usize - 1).min(BACKOFF.len() - 1)] as f64;
        let held_since = stuck[0].queued_at;
        let held_minutes = ((now - held_since).max(0.0) / 60.0).floor();
        let next = if route.is_some() {
            format!(
                "The next reminder comes in {} min unless they are delivered, and replaces this \
                 one if it is still unread.",
                (wait / 60.0).round()
            )
        } else {
            "No agent can be told without queueing this behind the jam it reports, so this is \
             the only alarm while it lasts."
                .to_owned()
        };
        let text = format!(
            "[agentctl daemon] {}: the owner's chat messages to {agent} are not being \
             delivered: {} request(s) waiting, the oldest for {held_minutes:.0} min (since {}). \
             Why: {reason}. {}{next}",
            crate::chat_trace::et_clock(now),
            stuck.len(),
            crate::chat_trace::et_clock(held_since),
            owner_wait_hint(&agent, reason),
        );
        let message_id = format!("agent-watch-owner-stuck-{agent}-{}", now as u64);
        let sent = match route.as_deref() {
            Some(recipient) => notifier
                .notify_urgent_with_kind(SendKind::WatcherNotice, recipient, &text, &message_id)
                .map(|outcome| {
                    row["outcome"] = json!(outcome);
                    OwnerStuckEpisode {
                        kind: kind.to_owned(),
                        step,
                        last_at: now,
                        next_at: now + wait,
                        message_id: Some(message_id.clone()),
                        recipient: Some(recipient.to_owned()),
                        alarmed: false,
                    }
                }),
            None => {
                let (raised, outcome) = alarm_owner(notifier, &text, &message_id);
                row["alarm"] = outcome;
                Ok(OwnerStuckEpisode {
                    kind: kind.to_owned(),
                    step,
                    last_at: now,
                    next_at: now + wait,
                    message_id: None,
                    recipient: None,
                    alarmed: raised,
                })
            }
        };
        match sent {
            Ok(next_episode) => {
                still.insert(agent.clone(), now);
                episodes.insert(agent.clone(), next_episode);
                row["reported"] = json!(true);
            }
            Err(error) => {
                keep(&mut still, &mut episodes, episode);
                row["error"] = json!(error.to_string());
            }
        }
        rows.push(row);
    }
    // An episode that ended (its requests delivered) takes its live notice with it.
    if !options.check_only {
        for (agent, ended) in &state.owner_stuck_backoff {
            if episodes.contains_key(agent) {
                continue;
            }
            if let Some(previous) = ended.message_id.as_deref() {
                let holder = ended.recipient.as_deref().unwrap_or(&options.coordinator);
                if let Err(error) = notifier.withdraw(holder, previous) {
                    log(format_args!(
                        "the owner-stuck notice {previous} about {agent} could not be withdrawn \
                         from {holder}'s queue: {error}"
                    ));
                }
            }
        }
    }
    state.owner_stuck_reported = still;
    state.owner_stuck_backoff = episodes;
    rows
}

/// The kind of refusal that holds a queue and typed nothing, for the escalation (#834), or
/// `None` for a reason that is no fault of the pane (a busy agent, a lock wait) or not one of
/// these refusals.
fn held_kind(reason: &str) -> Option<&'static str> {
    if reason.contains(crate::agent::HEAD_OF_LINE_SLASH_HELD) {
        // A busy pane isn't a fault, but a slash it has held past the
        // stale bound is a head-of-line block worth one report (#3180):
        // ordinary prompts pass it now, and the slash itself still waits
        // for an idle pane nobody may have noticed it needs.
        Some("slash-held")
    } else if crate::chat_service::owner_alarm::waiting_on_busy_agent(Some(reason)) {
        None
    } else if crate::submission::is_composer_unreadable(reason)
        || reason.contains("composer_unreadable")
    {
        Some("composer-unreadable")
    } else if crate::submission::is_input_stalled(reason) {
        Some("input-stalled")
    } else if reason.contains("refusing input") {
        Some("input-refused")
    } else if reason.contains("did not type")
        || reason.contains("last status=staged")
        || reason.contains("unsent draft")
        || reason.contains("composer already holds unsubmitted text")
    {
        Some("draft")
    } else if crate::unknown_harness::is_stranded_prompt(reason)
        && !crate::submission::is_late_paste_lost(reason)
    {
        // A prompt left unsent in the editor after its Enter presses holds every later
        // prompt until it leaves (#2804): named, not left silent.
        Some("stranded")
    } else if reason.contains("last status=unknown") {
        // Unknown is not a busy pane (#1603 agentctl-orphaned-harness): the
        // harness may have exited, or may live outside the pane's foreground.
        // This outranks the drain's own limits, because a slow probe wraps
        // the unknown wait in its deadline words; the specific refusals above
        // still win, and working was already silent.
        Some("unknown-status")
    } else if drain_limit(reason) {
        None
    } else {
        // Any other refusal that typed nothing, such as a pane stopped in a menu or dialog
        // (#2804): reported once per hold rather than left silent.
        Some("refused")
    }
}

/// Whether `reason` is one of the drain's own limits rather than a fault of the pane: its
/// deadline, its prompt limit, burst pacing between deliveries, or a lock another holder kept.
/// None of them is reported as a hold, and none ends the report of one (#2804).
fn drain_limit(reason: &str) -> bool {
    reason.contains("deadline passed")
        || reason.contains("typed its limit of")
        || reason.contains("burst pacing")
        || reason.contains("stayed held for the drain's")
}

/// What to do about a queue held by a refusal of `kind`, as one sentence ending in a space.
fn held_hint(agent: &str, kind: &str, reason: &str) -> String {
    match kind {
        "composer-unreadable" => format!(
            "agentctl cannot find {agent}'s input box: the pane's terminal grid reads blank while \
             its harness is alive (the blank_grid state), so it types nothing. Look at the pane \
             (`agentctl attach {agent}`); if it stays blank, the harness has likely stopped \
             drawing (a redraw key did not help in the case seen): restart it on the same \
             session in that pane, then run `agentctl anchor {agent} --replace`. "
        ),
        "input-stalled" => format!(
            "{agent}'s harness has not drawn a prompt agentctl pasted into it, so it is not \
             taking terminal input. agentctl sends it no key and types nothing else into it; it \
             presses Enter on that prompt only once the whole prompt shows in the editor, and \
             the queued messages follow. Look at the pane (`agentctl attach {agent}`) without \
             typing; if it stays frozen, restart the harness on the same session (stop, then \
             start --resume). "
        ),
        "input-refused" if reason.contains("--replace") => format!(
            "{agent}'s pane runs a new process that agentctl will not type into until someone \
             confirms it is {agent}: look at the pane, then run `agentctl anchor {agent} \
             --replace`. "
        ),
        "input-refused" => format!(
            "agentctl cannot prove that the pane still runs {agent}; the reason names the check \
             that failed and what to run. "
        ),
        "stranded" => format!(
            "a prompt agentctl typed sits unsent in {agent}'s editor, and every later prompt waits \
             behind it; agentctl presses Enter on it at each pass and never types it again. Look \
             at the pane (`agentctl attach {agent}`): submit or clear the prompt there, and the \
             queue moves. "
        ),
        "unknown-status" => format!(
            "{agent}'s pane reports unknown status, so agentctl cannot prove its harness is \
             ready and types nothing. Run `agentctl doctor` and look at the pane (`agentctl \
             attach {agent}`) before reviving it: its harness may have exited, or may still be \
             alive outside the pane's foreground. "
        ),
        "slash-held" => format!(
            "an idle-gated slash command waits for {agent}'s pane to go idle, and ordinary \
             prompts behind it pass it, so only the slash itself is delayed. It is typed once \
             the current turn ends; look at the pane (`agentctl attach {agent}`) if that turn \
             should have ended by now. "
        ),
        "refused" => format!(
            "every attempt stops before typing for the reason above, a state of {agent}'s pane \
             (a menu, dialog or question in the way, for instance). Look at the pane \
             (`agentctl attach {agent}`) and clear what is in the way; the queued messages \
             follow in order. "
        ),
        _ => owner_wait_hint(agent, reason),
    }
}

/// Escalate each queue this pass's drain left stale behind a refusal that typed nothing (#834
/// agentctl-composer-unreadable-escalation): an unreadable composer, a refused recipient check,
/// a draft in the way, or an unknown pane status (#1603 agentctl-orphaned-harness). Such a queue
/// fails silently otherwise: its senders see their messages accepted, and the agent never sees
/// them. Once per hold (per agent and kind of refusal), the
/// manager the role walk chose is told, at watcher rank, with the configured sink and the
/// notice fallbacks after the managers; about the designated coordinator itself, whose own
/// queue that notice would wait in, each local agent with a message held there is told as well,
/// beside whoever [`DirectRoutes::route`] reaches (which also skips every queue held this
/// pass), and agent-teams senders are named in the row (their receipts carry the hold). With no
/// agent route, one owner alarm is raised for the hold (#844 watch-notice-route). The stale
/// threshold is `--queue-stale-minutes`. Returns one row per held queue; the drain row gains
/// `held`.
fn report_held_queues(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    queue_drains: &mut [Value],
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    let mut rows = Vec::new();
    let mut still = BTreeMap::new();
    // Every queue held this pass: none of them is a place for a notice about a hold (#844).
    let held_now: BTreeSet<String> = queue_drains
        .iter()
        .filter(|drain| drain["stale"] == true)
        .filter(|drain| {
            drain["blocked"]
                .as_str()
                .or_else(|| drain["drain_error"].as_str())
                .and_then(held_kind)
                .is_some()
        })
        .filter_map(|drain| drain["name"].as_str().map(str::to_owned))
        .collect();
    for drain in queue_drains.iter_mut() {
        if drain["stale"] != true {
            continue;
        }
        let Some(agent) = drain["name"].as_str().map(str::to_owned) else {
            continue;
        };
        // A stale pass that names no hold (a drain limit, a busy agent, no reason at all) does
        // not end the one already reported, so a hold whose reason alternates is reported once,
        // not at every flip (#2804).
        let carry = |still: &mut BTreeMap<String, String>| {
            if let Some(previous) = state.held_reported.get(&agent) {
                still.insert(agent.clone(), previous.clone());
            }
        };
        let Some(reason) = drain["blocked"]
            .as_str()
            .or_else(|| drain["drain_error"].as_str())
            .map(str::to_owned)
        else {
            carry(&mut still);
            continue;
        };
        // A drain error (a Herdr call failing, say) is reported only under a known kind; the
        // catch-all is for refusals a drain names as its stop.
        let Some(kind) = held_kind(&reason)
            .filter(|kind| *kind != "refused" || drain["blocked"].as_str().is_some())
        else {
            carry(&mut still);
            continue;
        };
        drain["held"] = json!(kind);
        let remaining = drain["remaining"].as_u64().unwrap_or(0);
        let minutes = drain["oldest_seconds"].as_u64().unwrap_or(0) / 60;
        let mut row = json!({"agent": agent, "kind": kind, "remaining": remaining,
                             "oldest_minutes": minutes, "reason": reason,
                             "blocked_id": drain["blocked_id"].clone(),
                             "blocked_age_seconds": drain["blocked_age_seconds"].clone()});
        // The prompt the drain stops at, named with its age (#2804).
        let held_by = drain["blocked_id"]
            .as_str()
            .map(|id| {
                let age = drain["blocked_age_seconds"]
                    .as_u64()
                    .map(|seconds| format!(", queued {} min ago", seconds / 60))
                    .unwrap_or_default();
                format!(" The drain stops at prompt {id}{age}.")
            })
            .unwrap_or_default();
        if state.held_reported.get(&agent).map(String::as_str) == Some(kind) {
            still.insert(agent.clone(), kind.to_owned());
            row["reported"] = json!(true);
            rows.push(row);
            continue;
        }
        let hint = held_hint(&agent, kind, &reason);
        let mut recipients = Vec::new();
        let mut remote = Vec::new();
        // The role, not the configured sink: a stale `--coordinator`
        // names an ordinary lane, and its senders don't need telling
        // past the manager the walk already chose, while the
        // designated coordinator's senders do whoever the sink is.
        if routes.is_coordinator(&agent, options) {
            let mut mine: BTreeMap<String, usize> = BTreeMap::new();
            for (_, sender, route) in probe.queued_senders(&agent) {
                if route.starts_with("agentctl") {
                    if sender != agent {
                        *mine.entry(sender).or_default() += 1;
                    }
                } else if !remote.contains(&sender) {
                    remote.push(sender);
                }
            }
            for (sender, count) in mine {
                let (count, verb) = if count == 1 {
                    ("1 of your messages".to_owned(), "has")
                } else {
                    (format!("{count} of your messages"), "have")
                };
                recipients.push((
                    sender,
                    format!(
                        "[agentctl daemon] {count} to {agent} {verb} not reached it: its \
                         queue holds {remaining}, the oldest for {minutes} min, and every attempt \
                         types nothing. Why: {reason}. {hint}{agent} has not seen them and is \
                         not told; they are typed once its pane recovers. If yours cannot wait, \
                         reach the owner another way."
                    ),
                ));
            }
        }
        // The role walk's manager, then the sink and fallbacks; never the held agent.
        let general = if kind == "slash-held" {
            format!(
                "[agentctl daemon] a slash command to {agent} is held for an idle pane: \
                 {remaining} waiting, the oldest for {minutes} min.{held_by} Why: {reason}. \
                 {hint}"
            )
        } else {
            format!(
                "[agentctl daemon] messages to {agent} are held: {remaining} waiting, the \
                 oldest for {minutes} min, and every attempt types nothing.{held_by} Why: \
                 {reason}. {hint}"
            )
        };
        let route = routes.route(&agent, &held_now, options);
        if let Some(recipient) = &route {
            recipients.push((recipient.clone(), general.clone()));
        }
        row["notice_to"] = json!(route.as_deref().unwrap_or("owner alarm"));
        row["remote_senders"] = json!(remote);
        if options.check_only {
            row["due"] = json!(true);
            rows.push(row);
            continue;
        }
        let mut told = Vec::new();
        let mut errors = Vec::new();
        // A held-queue notice expires well past the stale threshold that raised it,
        // and replaces any still-pending copy about the same hold (#1157).
        let held_ttl = (options.queue_stale * 3).max(NOTICE_TTL);
        let held_key = format!("held:{agent}:{kind}");
        for (recipient, text) in &recipients {
            let message_id = format!("agent-watch-held-{agent}-{recipient}-{}", now as u64);
            match notifier.notify_urgent_expiring_with_kind(
                SendKind::WatcherNotice,
                recipient,
                text,
                &message_id,
                Some(held_ttl),
                Some(&held_key),
            ) {
                Ok(_) => told.push(recipient.clone()),
                Err(error) => errors.push(json!({"to": recipient, "error": error.to_string()})),
            }
        }
        if route.is_none() {
            let alarm_id = format!("agent-watch-held-{agent}-{}", now as u64);
            let (raised, outcome) = alarm_owner(notifier, &general, &alarm_id);
            row["alarm"] = outcome;
            if raised {
                told.push("owner alarm".to_owned());
            }
        }
        // Told once a notice is queued, or when there is no one here to tell (only agent-teams
        // senders, whose receipts carry the hold); a hold whose every notice failed is tried
        // again next pass.
        if !told.is_empty() || recipients.is_empty() {
            still.insert(agent.clone(), kind.to_owned());
            row["reported"] = json!(true);
        }
        row["told"] = json!(told);
        if !errors.is_empty() {
            row["errors"] = json!(errors);
        }
        rows.push(row);
    }
    state.held_reported = still;
    rows
}

/// What to do about owner requests held for `reason`, as one sentence ending in a space.
fn owner_wait_hint(agent: &str, reason: &str) -> String {
    // An idle Muse whose editor holds a draft reads `staged`; agentctl submits a draft it typed
    // itself before it gives up, so one still there is not its own.
    if reason.contains("did not type")
        || reason.contains("last status=staged")
        || reason.contains("composer already holds unsubmitted text")
    {
        format!(
            "A person's draft (or one agentctl cannot recognise) is in {agent}'s editor; submit or \
             clear it in the pane (`agentctl attach {agent}`), and delivery resumes. "
        )
    } else if reason.contains("unsent draft") {
        format!(
            "agentctl could not submit a draft it typed into {agent}'s editor; press Enter in the \
             pane (`agentctl attach {agent}`), and delivery resumes. "
        )
    } else if crate::submission::is_input_stalled(reason) {
        format!(
            "{agent}'s harness has not drawn a prompt agentctl pasted into it (it is not taking \
             terminal input); nothing else is typed into it until that prompt shows. Restart the \
             harness on the same session if it stays frozen. "
        )
    } else {
        "`agentctl chat status --registry REGISTRY --bridge-state DIR` shows the requests. "
            .to_owned()
    }
}

/// How long a draft of ours may sit unsent in an idle agent's editor
/// before the sweep submits it (#731 agentctl-paste-tail-flush).
const DRAFT_SWEEP_AGE: Duration = Duration::from_secs(60);

/// What one sweep read of an editor shows: whether any editor was
/// recognised, the draft it holds, and the draft's first line (#1546).
/// Muse has no generic `composer_view`; its draft comes from the Muse
/// editor reader, so a Muse pane is visible to the sweep like any other.
pub(crate) fn editor_draft(
    harness: &str,
    screen: &str,
) -> (bool, Option<crate::stale_draft::Draft>, String) {
    if harness == "muse" {
        let plain = crate::harness_tui::plain(screen);
        let readable = crate::client::muse_screen_has_composer(&plain);
        let draft = crate::client::muse_verified_process_editor_draft(&plain);
        let first_line = match &draft {
            Some(crate::stale_draft::Draft::Text(rows)) => rows
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
                .to_owned(),
            Some(other) => other.describe(),
            None => String::new(),
        };
        return (readable, draft, first_line);
    }
    let view = crate::submission::composer_view(harness, screen);
    let readable = view.is_some();
    let first_line = view.as_ref().map_or_else(String::new, |view| {
        view.composer
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned()
    });
    let draft = view.as_ref().and_then(crate::submission::composer_draft);
    (readable, draft, first_line)
}

/// The ID of a prompt stranded in `queue` (typed, then put back in its
/// inbox with `stranded_at`), when one is recorded (#1546).
fn stranded_prompt_id(queue: &std::path::Path) -> Option<String> {
    for phase in ["inbox", "inbox.v2", "inflight"] {
        let Ok(entries) = std::fs::read_dir(queue.join(phase)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let Ok(document) = crate::agent::read_private_json(&path) else {
                continue;
            };
            if document.get("stranded_at").is_some_and(|at| !at.is_null()) {
                if let Some(id) = document.get("id").and_then(serde_json::Value::as_str) {
                    return Some(id.to_owned());
                }
            }
        }
    }
    None
}

/// Text of the stranded prompt in `queue`, for placeholder attribution (#1691).
fn stranded_prompt_text(queue: &std::path::Path) -> Option<String> {
    for phase in ["inbox", "inbox.v2", "inflight"] {
        let Ok(entries) = std::fs::read_dir(queue.join(phase)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let Ok(document) = crate::agent::read_private_json(&path) else {
                continue;
            };
            if document.get("stranded_at").is_some_and(|at| !at.is_null()) {
                if let Some(text) = document.get("text").and_then(serde_json::Value::as_str) {
                    return Some(text.to_owned());
                }
            }
        }
    }
    None
}

/// Whether `screen`'s newest paste placeholder matches `text` by size (#1691).
fn placeholder_matches_stranded(screen: &str, text: &str) -> bool {
    let labels = crate::submission::placeholder_labels(screen);
    if let Some(label) = labels.last() {
        if let Some(m) = crate::stale_draft::pasted_line_count_pub(label) {
            if crate::submission::expected_line_counts(text).contains(&m) {
                return true;
            }
        }
    }
    screen.contains(&format!("[Pasted Content {} chars]", text.chars().count()))
}

/// The idle sweep over editor drafts (#731 agentctl-paste-tail-flush):
/// a draft the agent's own queue records prove agentctl typed — a whole
/// prompt or a paste tail fragment of one — that has sat unsent for
/// [`DRAFT_SWEEP_AGE`] gets Enter, with a notice to the coordinator.
/// Text agentctl cannot recognise as its own is never submitted or
/// cleared (the quarantines report already covers it as a staged pane).
/// A flush that fails twice is reported blocked, once per draft.
fn sweep_editor_drafts(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    screens: Vec<(String, String, String)>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    let mut rows = Vec::new();
    // A draft blocks the pane it sits in, so no notice about it goes there (#844).
    let no_jams = BTreeSet::new();
    for (agent, screen, harness) in screens {
        let (readable, draft, first_line) = editor_draft(&harness, &screen);
        let Some(draft) = draft else {
            state.draft_sweeps.remove(&agent);
            if !readable {
                // No recognisable editor: a stranded paste may sit in a
                // pane this reader cannot parse (a busy layout, a tall
                // draft). That is a finding, never a silent skip (#1546).
                if let Some((queue, id)) = probe
                    .agent_queue(&agent)
                    .and_then(|queue| stranded_prompt_id(&queue).map(|id| (queue, id)))
                {
                    // Placeholder attribution (#1691): a stranded paste drawn
                    // only as a placeholder in an unparseable composer is still
                    // ours when its size matches; flush it instead of only
                    // reporting it unreadable.
                    if !options.check_only {
                        if let Some(text) = stranded_prompt_text(&queue) {
                            if placeholder_matches_stranded(&screen, &text) {
                                match notifier.flush_draft(&agent) {
                                    Ok(evidence) => {
                                        rows.push(json!({"agent": agent, "id": id, "draft": "ours-placeholder", "action": "flushed", "detail": evidence}));
                                        continue;
                                    }
                                    Err(_) => {
                                        rows.push(json!({"agent": agent, "id": id, "draft": "ours-placeholder", "action": "quarantine-possibly-submitted"}));
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                    let _ = queue;
                    let fingerprint = format!("unreadable:{id}");
                    let entry = state
                        .unattributed_drafts
                        .entry(agent.clone())
                        .or_insert_with(|| DraftSweep {
                            first_seen: now,
                            fingerprint: fingerprint.clone(),
                            failures: 0,
                            blocked_reported: false,
                        });
                    if entry.fingerprint != fingerprint {
                        *entry = DraftSweep {
                            first_seen: now,
                            fingerprint: fingerprint.clone(),
                            failures: 0,
                            blocked_reported: false,
                        };
                    }
                    let age = (now - entry.first_seen).max(0.0);
                    let mut row = json!({"agent": agent, "draft": "unreadable",
                                         "id": id, "age_seconds": age});
                    if !options.check_only
                        && age >= DRAFT_SWEEP_AGE.as_secs_f64()
                        && !entry.blocked_reported
                    {
                        entry.blocked_reported = true;
                        let _ = tell_about(
                            &routes,
                            notifier,
                            &agent,
                            &no_jams,
                            &format!(
                                "BLOCKED: {agent}'s pane shows no recognisable editor, \
                                 and a prompt agentctl typed sits stranded in its queue \
                                 ({id}); deliveries to {agent} have been blocked for {}s. \
                                 Look in {agent}'s pane: submit or clear what is in its \
                                 input box.",
                                age as u64
                            ),
                            &format!("draft-unreadable:{agent}:{fingerprint}"),
                            options,
                        );
                        row["blocked"] = json!(true);
                    }
                    rows.push(row);
                }
                continue;
            }
            state.unattributed_drafts.remove(&agent);
            continue;
        };
        let Some(queue) = probe.agent_queue(&agent) else {
            continue;
        };
        // Attribute under the vouching the flush itself applies, so a draft
        // the sweep calls ours is the draft the flush will submit (#1546):
        // Muse takes back steers it showed as taken (Recent); Claude and
        // Codex recall the newest prompt with the history keys (Unproven).
        let vouching = if harness == "muse" {
            crate::stale_draft::Vouching::Recent
        } else {
            crate::stale_draft::Vouching::Unproven
        };
        let prompt = crate::stale_draft::find(
            &queue,
            &draft,
            vouching,
            UNIX_EPOCH + Duration::from_secs_f64(now.max(0.0)),
        );
        let Some(prompt) = prompt else {
            // Not ours that we can prove: it may be a person typing, so it
            // is never flushed or cleared — but it blocks every delivery to
            // this pane, so it is a finding with its first line and how long
            // it has blocked (#808).
            state.draft_sweeps.remove(&agent);
            let fingerprint = format!("{:016x}", stable_hash(&format!("{draft:?}")));
            let entry = state
                .unattributed_drafts
                .entry(agent.clone())
                .or_insert_with(|| DraftSweep {
                    first_seen: now,
                    fingerprint: fingerprint.clone(),
                    failures: 0,
                    blocked_reported: false,
                });
            if entry.fingerprint != fingerprint {
                *entry = DraftSweep {
                    first_seen: now,
                    fingerprint: fingerprint.clone(),
                    failures: 0,
                    blocked_reported: false,
                };
            }
            let age = (now - entry.first_seen).max(0.0);
            let first_line: String = first_line.chars().take(120).collect();
            let mut row = json!({"agent": agent, "draft": "unattributed",
                                 "first_line": first_line,
                                 "age_seconds": age, "blocked_seconds": age});
            if !options.check_only
                && age >= DRAFT_SWEEP_AGE.as_secs_f64()
                && !entry.blocked_reported
            {
                entry.blocked_reported = true;
                let _ = tell_about(
                    &routes,
                    notifier,
                    &agent,
                    &no_jams,
                    &format!(
                        "BLOCKED: {agent}'s composer holds unsubmitted text agentctl \
                         cannot attribute ({first_line:?}); deliveries to {agent} have \
                         been blocked for {}s. It may be a person's draft: press Enter \
                         in {agent}'s pane to send it, or clear it.",
                        age as u64
                    ),
                    &format!("draft-unattributed:{agent}:{fingerprint}"),
                    options,
                );
                row["blocked"] = json!(true);
            }
            rows.push(row);
            continue;
        };
        state.unattributed_drafts.remove(&agent);
        let fingerprint = format!("{:016x}", stable_hash(&format!("{draft:?}")));
        let entry = state
            .draft_sweeps
            .entry(agent.clone())
            .or_insert_with(|| DraftSweep {
                first_seen: now,
                fingerprint: fingerprint.clone(),
                failures: 0,
                blocked_reported: false,
            });
        if entry.fingerprint != fingerprint {
            *entry = DraftSweep {
                first_seen: now,
                fingerprint: fingerprint.clone(),
                failures: 0,
                blocked_reported: false,
            };
        }
        let age = prompt
            .typed_at
            .filter(|typed_at| *typed_at > 0.0)
            .map_or(now - entry.first_seen, |typed_at| now - typed_at);
        if options.check_only {
            rows.push(json!({"agent": agent, "id": prompt.id, "draft": "ours",
                             "due": true, "age_seconds": age.max(0.0)}));
            continue;
        }
        if age < DRAFT_SWEEP_AGE.as_secs_f64() {
            rows.push(json!({"agent": agent, "id": prompt.id, "draft": "ours",
                             "action": "waiting", "age_seconds": age.max(0.0)}));
            continue;
        }
        match notifier.flush_draft(&agent) {
            Ok(evidence) => {
                state.draft_sweeps.remove(&agent);
                let _ = tell_about(
                    &routes,
                    notifier,
                    &agent,
                    &no_jams,
                    &format!(
                        "agentctl watch flushed an unsent draft agentctl had typed into \
                         {agent}'s editor (idle sweep): {evidence}"
                    ),
                    &format!("draft-swept:{agent}:{}", prompt.id),
                    options,
                );
                rows.push(json!({"agent": agent, "id": prompt.id, "draft": "ours",
                                 "action": "flushed", "detail": evidence}));
            }
            Err(error) => {
                let failures = {
                    let entry =
                        state
                            .draft_sweeps
                            .entry(agent.clone())
                            .or_insert_with(|| DraftSweep {
                                first_seen: now,
                                fingerprint: fingerprint.clone(),
                                failures: 0,
                                blocked_reported: false,
                            });
                    entry.failures += 1;
                    entry.failures
                };
                let mut row = json!({"agent": agent, "id": prompt.id, "draft": "ours",
                                     "action": "flush-failed", "failures": failures,
                                     "detail": error.to_string()});
                if failures >= 2
                    && !state
                        .draft_sweeps
                        .get(&agent)
                        .is_some_and(|entry| entry.blocked_reported)
                {
                    if let Some(entry) = state.draft_sweeps.get_mut(&agent) {
                        entry.blocked_reported = true;
                    }
                    let _ = tell_about(
                        &routes,
                        notifier,
                        &agent,
                        &no_jams,
                        &format!(
                            "BLOCKED: agentctl watch could not flush an unsent draft it \
                             typed into {agent}'s editor after {failures} tries: {error}. \
                             Press Enter in {agent}'s pane, or clear it if it is yours."
                        ),
                        &format!("draft-sweep-blocked:{agent}:{}", prompt.id),
                        options,
                    );
                    row["blocked"] = json!(true);
                }
                rows.push(row);
            }
        }
    }
    rows
}

/// The harness-agnostic stuck-paste backstop (#1560): the primary path
/// that submits a stuck delivered prompt in every pane, whatever TUI draws
/// it. The per-harness sweep above runs first on the same screens and
/// stays a refinement: it confirms faster and reads paste placeholders,
/// but a reader that cannot parse never gates this path, which needs only
/// screen text (see [`crate::paste_backstop`]).
///
/// A delivered prompt that fuzzy-matches at the bottom of the pane on
/// [`BackstopConfig::polls`] consecutive polls spanning at least
/// [`BackstopConfig::span`], with the screen static between them, gets one
/// Enter, at most [`BackstopConfig::max_presses`] per prompt, spaced out;
/// every press is noticed, and a prompt still stuck after the cap raises
/// one BLOCKED notice naming the pane. A prompt clears once its text
/// leaves the lower region. Enter is never pressed for text agentctl did
/// not deliver (the match set is its own queue records), nor while an
/// approval, permission or picker prompt shows, nor while a harness
/// reader knows the agent is busy.
fn sweep_paste_backstop(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    screens: Vec<(String, String, String)>,
    flushed: &BTreeSet<String>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    use crate::paste_backstop::{
        delivered_prompts, match_region, static_fingerprint, BackstopConfig,
    };
    let config = BackstopConfig::default();
    let mut rows = Vec::new();
    // A stuck paste blocks the pane it sits in, so no notice about it goes
    // there (#844).
    let no_jams = BTreeSet::new();
    for (agent, screen, harness) in screens {
        let Some(queue) = probe.agent_queue(&agent) else {
            state.general_backstop.remove(&agent);
            continue;
        };
        let candidates = delivered_prompts(&queue, now, config.expire);
        // A blank screen is a mid-redraw read, not evidence either way:
        // it mustn't retire a pressed prompt whose paste may still be
        // sitting there, any more than it can match a new one (#3441).
        if screen.trim().is_empty() {
            if let Some(entry) = state.general_backstop.get(&agent) {
                rows.push(json!({"agent": agent, "id": entry.prompt_id,
                                 "backstop": "held-blank"}));
            }
            continue;
        }
        // Dispose of a pressed entry on its own evidence before
        // accepting whatever matches now (#3441). Candidates come back
        // newest first, so the prompts queued behind a rescue drain
        // onto the screen at once, and a newer match would otherwise
        // replace the old entry without its recovery stamp — leaving
        // an unconfirmed record a permanent candidate after its own
        // rescue. One that left without a press proved nothing, and
        // the ordinary consumed path below still clears it.
        if let Some(entry) = state.general_backstop.get(&agent).cloned() {
            if entry.presses > 0
                && crate::paste_backstop::prompt_text(&queue, &entry.prompt_id)
                    .is_some_and(|old| match_region(&old, &screen, &config).is_none())
            {
                state.general_backstop.remove(&agent);
                let recovered = !options.check_only;
                if recovered {
                    crate::submission::note_region_recovered(
                        &queue,
                        &entry.prompt_id,
                        &format!(
                            "the watcher backstop pressed Enter {} time(s) on this \
                             stuck prompt, matched in the pane's lower region, and \
                             then saw it leave the region",
                            entry.presses
                        ),
                    );
                }
                rows.push(json!({"agent": agent, "id": entry.prompt_id,
                                 "backstop": "consumed", "recovered": recovered}));
            }
        }
        let matched = candidates.iter().find_map(|prompt| {
            match_region(&prompt.text, &screen, &config).map(|found| (prompt, found))
        });
        let Some((prompt, _found)) = matched else {
            if let Some(entry) = state.general_backstop.remove(&agent) {
                rows.push(json!({"agent": agent, "id": entry.prompt_id,
                                 "backstop": "consumed", "recovered": false}));
            }
            continue;
        };
        let prompt_id = prompt.id.clone();
        // Busy guard: a harness reader that knows a turn is running holds
        // the backstop; the echoed prompt in its transcript is not stuck.
        if crate::submission::running_turn(&screen) == Some(true) {
            if let Some(entry) = state.general_backstop.get_mut(&agent) {
                entry.polls = 0;
                entry.first_matched = now;
            }
            rows.push(json!({"agent": agent, "id": prompt_id,
                             "backstop": "held-busy"}));
            continue;
        }
        // Approval guard (#671 path): Enter must never answer an approval,
        // permission or picker prompt. When unsure, notice and don't press.
        let named = (!harness.is_empty()).then_some(harness.as_str());
        let approval = approval_prompt_line(&screen, named).or_else(|| {
            blocked_finding_for(&screen, named)
                .and_then(|(kind, detail)| (kind == EpisodeKind::ApprovalPrompt).then_some(detail))
        });
        if let Some(detail) = approval {
            let entry = state
                .general_backstop
                .entry(agent.clone())
                .or_insert_with(|| BackstopEntry {
                    prompt_id: prompt_id.clone(),
                    first_matched: now,
                    polls: 0,
                    presses: 0,
                    failures: 0,
                    last_press_at: None,
                    region_hash: 0,
                    blocked_reported: false,
                    held_reported: false,
                });
            entry.polls = 0;
            entry.first_matched = now;
            let mut row = json!({"agent": agent, "id": prompt_id,
                                 "backstop": "held-approval", "detail": detail});
            if !options.check_only && !entry.held_reported {
                entry.held_reported = true;
                let _ = tell_about(
                    &routes,
                    notifier,
                    &agent,
                    &no_jams,
                    &format!(
                        "agentctl watch backstop held: a prompt agentctl delivered to \
                         {agent} looks stuck in its pane, but an approval or permission \
                         prompt is showing ({detail}); nothing was pressed. Answer it in \
                         {agent}'s pane, then the backstop will submit the prompt."
                    ),
                    &format!("gen-backstop-held:{agent}:{prompt_id}"),
                    options,
                );
                row["noticed"] = json!(true);
            }
            rows.push(row);
            continue;
        }
        let region_hash = static_fingerprint(&screen, &config);
        let entry = state
            .general_backstop
            .entry(agent.clone())
            .or_insert_with(|| BackstopEntry {
                prompt_id: prompt_id.clone(),
                first_matched: now,
                polls: 0,
                presses: 0,
                failures: 0,
                last_press_at: None,
                region_hash,
                blocked_reported: false,
                held_reported: false,
            });
        if entry.prompt_id != prompt_id {
            *entry = BackstopEntry {
                prompt_id: prompt_id.clone(),
                first_matched: now,
                polls: 0,
                presses: 0,
                failures: 0,
                last_press_at: None,
                region_hash,
                blocked_reported: false,
                held_reported: false,
            };
        }
        // Static guard: any real screen change restarts the poll run.
        if entry.region_hash != region_hash {
            entry.region_hash = region_hash;
            entry.polls = 1;
            entry.first_matched = now;
        } else {
            entry.polls = entry.polls.saturating_add(1);
        }
        let span = (now - entry.first_matched).max(0.0);
        let due = entry.polls >= config.polls && span >= config.span.as_secs_f64();
        let spaced = entry
            .last_press_at
            .is_none_or(|at| now - at >= config.press_spacing.as_secs_f64());
        if options.check_only {
            rows.push(json!({"agent": agent, "id": prompt_id, "backstop": "ours",
                             "action": if due { "due" } else { "waiting" },
                             "polls": entry.polls, "span_seconds": span,
                             "presses": entry.presses}));
            continue;
        }
        if entry.presses >= config.max_presses || entry.failures >= config.max_presses {
            let mut row = json!({"agent": agent, "id": prompt_id,
                                 "backstop": "blocked", "presses": entry.presses,
                                 "failures": entry.failures});
            if !entry.blocked_reported {
                entry.blocked_reported = true;
                let pane = probe.agent_pane(&agent).unwrap_or_else(|| "?".to_owned());
                let _ = tell_about(
                    &routes,
                    notifier,
                    &agent,
                    &no_jams,
                    &format!(
                        "BLOCKED: a prompt agentctl delivered to {agent} (message \
                         {prompt_id}) is still unsubmitted in pane {pane} after {} \
                         Enter press(es); deliveries to {agent} are blocked. Press \
                         Enter in {agent}'s pane, or clear the text if it is yours.",
                        entry.presses
                    ),
                    &format!("gen-backstop-blocked:{agent}:{prompt_id}"),
                    options,
                );
                row["blocked"] = json!(true);
            }
            rows.push(row);
            continue;
        }
        if due && spaced && !flushed.contains(&agent) {
            match notifier.press_enter(&agent) {
                Ok(evidence) => {
                    entry.presses += 1;
                    entry.last_press_at = Some(now);
                    entry.polls = 0;
                    entry.first_matched = now;
                    let presses = entry.presses;
                    let _ = tell_about(
                        &routes,
                        notifier,
                        &agent,
                        &no_jams,
                        &format!(
                            "agentctl watch backstop pressed Enter on a stuck prompt \
                             agentctl had delivered to {agent} (message {prompt_id}, \
                             press {presses} of {}): {evidence}",
                            config.max_presses
                        ),
                        &format!("gen-backstop:{agent}:{prompt_id}:{presses}"),
                        options,
                    );
                    rows.push(json!({"agent": agent, "id": prompt_id,
                                     "backstop": "pressed", "presses": presses,
                                     "detail": evidence}));
                }
                Err(error) => {
                    entry.failures += 1;
                    entry.last_press_at = Some(now);
                    rows.push(json!({"agent": agent, "id": prompt_id,
                                     "backstop": "press-failed",
                                     "failures": entry.failures,
                                     "detail": error.to_string()}));
                }
            }
            continue;
        }
        rows.push(json!({"agent": agent, "id": prompt_id, "backstop": "ours",
                         "action": "waiting", "polls": entry.polls,
                         "span_seconds": span, "presses": entry.presses,
                         "end_row": _found.end_row}));
    }
    rows
}

/// The verdict-and-resend segment of one quarantine notice line: what the
/// filing recorded about arrival, and what to do next. An unattributable
/// quarantine is uncertain: the prompt may in fact have been delivered to
/// its target, so the sender is never told to send it again blind, which
/// duplicates a delivered request (#1427 agentctl-misroute-false-positive).
/// A filing that records whether the text reached the target pane (#2875)
/// says so, and the resend follows from it. A filing from before verdicts
/// were recorded decides nothing either way, so it takes the unproven
/// path: the same-id recheck, which re-reads arrival evidence before
/// requeueing.
fn quarantine_verdict(prompt: &QuarantinedPrompt) -> String {
    let QuarantinedPrompt {
        agent,
        id,
        path,
        error,
        owner,
        reached_pane,
        ..
    } = prompt;
    let error: String = error.chars().take(400).collect();
    let resend = if *owner {
        "It is one of the owner's chat requests; the chat bridge tells the owner too. If the \
         agent did not act on it, the owner can send it again in chat."
            .to_owned()
    } else {
        format!(
            "If {agent} did not act on it, send it again from its record: \
             `jq -r .text {} > FILE && agentctl send {agent} --file FILE`.",
            path.display()
        )
    };
    if let Some((answer, evidence)) = reached_pane {
        if answer == "yes" {
            format!(
                "Why: {error}. It reached {agent}'s pane: {evidence}. Do not send it again: a \
                 second copy would duplicate it."
            )
        } else if answer == "unproven" {
            format!(
                "Why: {error}. Whether it reached {agent}'s pane is unproven: {evidence}. Do \
                 not send it again under a new id; resending under this same id rechecks \
                 arrival before requeueing (`agentctl receipt {agent} {id}` shows it)."
            )
        } else {
            format!("Why: {error}. It did not reach {agent}'s pane: {evidence}. {resend}")
        }
    } else if error.contains("cannot be attributed") {
        format!(
            "Why: {error}. Whether it reached {agent}'s pane is unproven: this filing does \
             not record a verdict. Do not send it again under a new id; resending under this \
             same id rechecks arrival before requeueing (`agentctl receipt {agent} {id}` \
             shows it)."
        )
    } else {
        format!(
            "Why: {error}. Whether it reached {agent}'s pane is unproven: this filing does \
             not record a verdict (it may have reached another pane, or no agent at all). Do \
             not send it again under a new id; resending under this same id rechecks arrival \
             before requeueing (`agentctl receipt {agent} {id}` shows it)."
        )
    }
}

/// One recipient's quarantine notices for a pass: a single filing keeps
/// the long-standing single-notice wording; several filings batch into
/// digests naming each in full (#2983 misroute-notice-flood), so a
/// registry's stale backlog reaches the coordinator as one actionable
/// message per recipient instead of one message per filing. A group
/// whose rendered text would exceed the byte budget splits into
/// consecutive chunks, each carrying full per-filing detail: exactly
/// one notice for every realistic backlog, several only when one
/// notice would be undeliverable past the typed-prompt limit.
fn quarantine_notices<'a>(
    agent: &str,
    prompts: &'a [&'a QuarantinedPrompt],
) -> Vec<(&'a [&'a QuarantinedPrompt], String)> {
    if let [prompt] = prompts {
        return vec![(
            prompts,
            format!(
                "[agentctl daemon] a message to {agent} was quarantined as a PROBABLE \
                 MISROUTE and will not be retried: {}, beginning \"{}\". {}",
                prompt.id,
                prompt.excerpt,
                quarantine_verdict(prompt)
            ),
        )];
    }
    // Well under the 120 KiB typed-prompt limit: a digest is typed
    // into a composer, so chunks stay readable as well as deliverable.
    const DIGEST_BUDGET: usize = 32 * 1024;
    let lines: Vec<String> = prompts
        .iter()
        .map(|prompt| {
            format!(
                "\n- {}, beginning \"{}\". {}",
                prompt.id,
                prompt.excerpt,
                quarantine_verdict(prompt)
            )
        })
        .collect();
    // Split into consecutive ranges whose rendered lines fit the
    // budget; the header is two orders of magnitude under the
    // headroom, so line bytes alone decide the split.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut bytes = 0usize;
    for (index, line) in lines.iter().enumerate() {
        if index > start && bytes + line.len() > DIGEST_BUDGET {
            ranges.push((start, index));
            start = index;
            bytes = 0;
        }
        bytes += line.len();
    }
    ranges.push((start, prompts.len()));
    let parts = ranges.len();
    ranges
        .into_iter()
        .enumerate()
        .map(|(index, (from, to))| {
            let mut text = if parts == 1 {
                format!(
                    "[agentctl daemon] {} messages to {agent} were quarantined as PROBABLE \
                     MISROUTEs and will not be retried:",
                    prompts.len()
                )
            } else {
                format!(
                    "[agentctl daemon] {} messages to {agent} were quarantined as PROBABLE \
                     MISROUTEs and will not be retried (part {} of {parts}):",
                    prompts.len(),
                    index + 1
                )
            };
            for line in &lines[from..to] {
                text.push_str(line);
            }
            (&prompts[from..to], text)
        })
        .collect()
}

/// Report, once each, every prompt a drain quarantined as a probable misroute, however
/// old its filing (#2874: no lookback — a watcher down longer than the old six-hour
/// window still owes the notice, and its ledger key is kept while the filing exists):
/// what it was, why, and what to do next (#720 agentctl-muse-stale-draft). Such a prompt
/// is never typed again by itself, so without a notice it is simply lost. The resend
/// decision comes from the filing's recorded reach verdict (#2875): proven-not resends,
/// proven never does, and unproven — an uncertain quarantine (the prompt cannot be
/// attributed) or a filing from before verdicts were recorded — goes through the
/// same-id recheck, never a pane someone is told to read (#1427
/// agentctl-misroute-false-positive). New filings batch into one notice per recipient
/// per pass (#2983 misroute-notice-flood): owed-ness is preserved without converting a
/// stale backlog into one coordinator message per filing. The notice goes to the
/// coordinator at watcher rank. Returns a row for each such prompt, for the pass
/// report.
fn report_quarantines(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    let _ = now;
    let prompts = probe.quarantined_misroutes(0.0);
    // Ledger keys are kept while their filing exists, never aged out (#2874);
    // undelivered-filing keys are retained by their own report on the same rule.
    let live: BTreeSet<String> = prompts
        .iter()
        .map(|prompt| format!("{}/{}", prompt.agent, prompt.id))
        .collect();
    state
        .quarantines_reported
        .retain(|key, _| key.starts_with(UNDELIVERED_KEY) || live.contains(key));
    let mut rows = Vec::new();
    let mut due: BTreeMap<String, Vec<&QuarantinedPrompt>> = BTreeMap::new();
    let mut due_keys: BTreeSet<String> = BTreeSet::new();
    for prompt in &prompts {
        let key = format!("{}/{}", prompt.agent, prompt.id);
        let mut row = json!({"agent": prompt.agent, "id": prompt.id,
                             "path": prompt.path, "owner": prompt.owner});
        if state.quarantines_reported.contains_key(&key) {
            row["reported"] = json!(true);
            rows.push(row);
            continue;
        }
        if options.check_only {
            row["due"] = json!(true);
            rows.push(row);
            continue;
        }
        rows.push(row);
        due_keys.insert(key);
        due.entry(prompt.agent.clone()).or_default().push(prompt);
    }
    // Rows are pushed in filing order above; a send outcome lands on its
    // prompt's row by key, whichever order the digests go out in.
    let mut outcomes: BTreeMap<String, Value> = BTreeMap::new();
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    for (agent, group) in &due {
        for (chunk, text) in quarantine_notices(agent, group) {
            let digest_key = chunk
                .iter()
                .map(|prompt| format!("{}/{}", prompt.agent, prompt.id))
                .collect::<Vec<_>>()
                .join("\n");
            let message_id = format!("agent-watch-quarantine-{:016x}", stable_hash(&digest_key));
            // A delivery to this pane just went astray, so the notice goes elsewhere (#844).
            match tell_about(
                &routes,
                notifier,
                agent,
                &BTreeSet::new(),
                &text,
                &message_id,
                options,
            ) {
                Ok(outcome) => {
                    for prompt in chunk {
                        let key = format!("{}/{}", prompt.agent, prompt.id);
                        state
                            .quarantines_reported
                            .insert(key.clone(), prompt.failed_at);
                        outcomes.insert(key, outcome.clone());
                    }
                }
                Err(error) => {
                    for prompt in chunk {
                        errors.insert(format!("{}/{}", prompt.agent, prompt.id), error.to_string());
                    }
                }
            }
        }
    }
    for row in &mut rows {
        let key = format!(
            "{}/{}",
            row["agent"].as_str().unwrap_or_default(),
            row["id"].as_str().unwrap_or_default()
        );
        if !due_keys.contains(&key) {
            continue;
        }
        if let Some(outcome) = outcomes.get(&key) {
            row["reported"] = json!(true);
            row["outcome"] = outcome.clone();
        }
        if let Some(error) = errors.get(&key) {
            row["error"] = json!(error);
        }
    }
    rows
}

/// The ledger key prefix of a [`SenderStateKind`].
fn sender_state_key(kind: &SenderStateKind) -> &'static str {
    match kind {
        SenderStateKind::Pending(_) => "stale:",
        SenderStateKind::Held(_) => "held:",
        SenderStateKind::Expired(..) => "expired:",
        SenderStateKind::Stranded { .. } => "stranded:",
        SenderStateKind::ReclassifiedDelivered => "delivered:",
    }
}

/// Tell each registered sender, once per prompt, where its prompts stand when they did not end
/// delivered and no filing notice covers them (#2874 agentctl-send-pending-no-recipient): still
/// pending past the stale threshold, held untyped because the recipient's generation is unsure
/// (an incomplete rename or revive), or set aside untyped at the registry's pending bound. Each
/// line names the recipient, the message and what the sender should do: never resend a pending
/// or held prompt (a later drain types it, or the bound sets it aside and says so), and resend
/// an expired one, which was never typed. One notice per sender per pass lists every new line;
/// a line counts as told once that notice is queued, and its record lasts while the prompt
/// stays in that state. Expiries from before the watcher's first notice pass are left alone.
/// Returns one row per prompt considered, for the pass report.
fn report_sender_states(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let Some(states) = probe.sender_states() else {
        return Vec::new();
    };
    // Recorded for state compatibility; a set-aside older than the first notice pass is
    // still owed its notice (#2874), batched with the sender's other lines below.
    let _ = state.delivery_notices.notices_since.get_or_insert(now);
    let key_of = |item: &SenderState| {
        format!(
            "{}{}/{}->{}",
            sender_state_key(&item.kind),
            item.agent,
            item.id,
            item.sender
        )
    };
    let live: BTreeSet<String> = states.iter().map(key_of).collect();
    state.delivery_notices.told.retain(|key, _| {
        !["stale:", "held:", "expired:", "stranded:", "delivered:"]
            .iter()
            .any(|prefix| key.starts_with(prefix))
            || live.contains(key)
    });
    let registered = probe.registered_names().unwrap_or_default();
    let mut rows = Vec::new();
    let mut lines: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for item in &states {
        let SenderState {
            agent,
            id,
            path,
            sender,
            excerpt,
            queued_at,
            kind,
        } = item;
        if sender == agent || !registered.contains(sender.as_str()) {
            continue;
        }
        let waited = ((now - queued_at).max(0.0) / 60.0) as u64;
        let line = match kind {
            SenderStateKind::Pending(_) if now - queued_at < options.queue_stale.as_secs_f64() => {
                continue
            }
            SenderStateKind::Pending(reason) => format!(
                "{id} to {agent} (\"{excerpt}\") is still pending after {waited} min and was not \
                 typed{}. The watcher types it when {agent} is ready, or sets it aside untyped \
                 at the registry's pending bound and tells you. Do not resend: `agentctl receipt \
                 {agent} {id}` shows it.",
                reason
                    .as_deref()
                    .map(|reason| format!(
                        " (last attempt: {})",
                        reason.chars().take(200).collect::<String>()
                    ))
                    .unwrap_or_default()
            ),
            SenderStateKind::Held(reason) => format!(
                "{id} to {agent} (\"{excerpt}\") is HELD and was not typed: {}. It is delivered \
                 once that completes, or set aside untyped at the registry's pending bound and \
                 told. Do not resend: `agentctl receipt {agent} {id}` shows it.",
                reason.chars().take(300).collect::<String>()
            ),
            SenderStateKind::Expired(..) => format!(
                "{id} to {agent} (\"{excerpt}\") was set aside untyped after {waited} min at \
                 the registry's pending bound: it was NEVER typed, so sending it again is safe. \
                 Its exact text is kept in {} (text).",
                path.display()
            ),
            SenderStateKind::Stranded { ever_typed: false } => format!(
                "{id} to {agent} (\"{excerpt}\") was set aside because {agent} was archived: it \
                 was never typed, so sending it again (to a live recipient) is safe. Its exact \
                 text is kept in {} (text); `agentctl receipt {agent} {id}` shows it.",
                path.display()
            ),
            SenderStateKind::Stranded { ever_typed: true } => format!(
                "{id} to {agent} (\"{excerpt}\") was set aside because {agent} was archived, \
                 after an earlier pass had typed toward it: whether it arrived is for its \
                 receipt to decide, so do not send it again under a new id. `agentctl receipt \
                 {agent} {id}` shows it; resending under this same id rechecks arrival."
            ),
            SenderStateKind::ReclassifiedDelivered => format!(
                "{id} to {agent} (\"{excerpt}\") WAS delivered: it was first filed failed as \
                 unproven, and the target's transcript has since proved it arrived, so it is \
                 now recorded delivered. Do not send it again."
            ),
        };
        let key = key_of(item);
        let mut row = json!({"agent": agent, "id": id, "sender": sender,
                             "state": sender_state_key(kind).trim_end_matches(':')});
        if state.delivery_notices.told.contains_key(&key) {
            row["told"] = json!(true);
        } else {
            lines.entry(sender.clone()).or_default().push((key, line));
        }
        rows.push(row);
    }
    for (sender, items) in lines {
        let keys: Vec<&str> = items.iter().map(|(key, _)| key.as_str()).collect();
        if options.check_only {
            for row in rows
                .iter_mut()
                .filter(|row| row["sender"] == sender.as_str())
            {
                if row.get("told").is_none() {
                    row["due"] = json!(true);
                }
            }
            continue;
        }
        let mut text = "[agentctl daemon] where your messages stand:".to_owned();
        for (_, line) in &items {
            text.push_str("\n- ");
            text.push_str(line);
        }
        let message_id = format!(
            "agent-watch-sender-states-{:016x}",
            stable_hash(&keys.join("|"))
        );
        let told = notifier
            .notify_urgent_with_kind(SendKind::WatcherNotice, &sender, &text, &message_id)
            .is_ok();
        for (key, _) in &items {
            if told {
                state.delivery_notices.told.insert(key.clone(), now);
            }
        }
        for row in rows
            .iter_mut()
            .filter(|row| row["sender"] == sender.as_str() && row.get("told").is_none())
        {
            row["told"] = json!(told);
        }
    }
    rows
}

/// The notice a sender gets about its prompt to `agent` filed possibly submitted (#2874
/// agentctl-send-pending-no-recipient): why, and whether the text reached the target pane
/// (#2875), which decides the resend: `yes` never resends, `no` resends, and `unproven` —
/// or a filing made before drains recorded a verdict — resends only under the same id,
/// which rechecks arrival before requeueing.
fn possibly_submitted_notice(
    agent: &str,
    id: &str,
    age: u64,
    excerpt: &str,
    error: &str,
    path: &Path,
    reached_pane: Option<&(String, String)>,
) -> String {
    let opening = format!(
        "[agentctl daemon] your message to {agent} was filed failed and will not be \
         retried: {id}, filed {age} min ago, beginning \"{excerpt}\". Why: {error}."
    );
    let decision = match reached_pane {
        Some((answer, evidence)) if answer == "yes" => format!(
            "It reached {agent}'s pane: {evidence}. Do not send it again: a second copy would \
             duplicate it. `agentctl receipt {agent} {id}` shows it."
        ),
        Some((answer, evidence)) if answer == "unproven" => format!(
            "Whether it reached {agent}'s pane is unproven: {evidence}. Do not send it again \
             under a new id; send it again under this same id, which rechecks arrival \
             (transcript and composer) before requeueing, so it is typed only if it provably \
             never arrived. `agentctl receipt {agent} {id}` shows it."
        ),
        Some((_, evidence)) => format!(
            "It did not reach {agent}'s pane: {evidence}. Send it again under this same id: \
             its exact text is kept in {} (raw_text, else text).",
            path.display()
        ),
        None => format!(
            "This filing does not record whether it reached {agent}'s pane. Do not send it \
             again under a new id; send it again under this same id, which rechecks arrival \
             before requeueing. `agentctl receipt {agent} {id}` shows it."
        ),
    };
    format!("{opening} {decision}")
}

/// Tell, once per recipient, about every prompt a drain filed in `failed/` because its text can
/// never be typed or its delivery attempts ran out (#2804 agentctl-queue-undeliverable-head-blocks).
/// Such a prompt is never retried, and its sender's send may have returned before the drain met
/// it, so without a notice nobody would know. Its sender is told when it is an agent of this
/// registry other than the recipient, and the coordinator through [`tell_about`] (its route,
/// fallbacks and owner alarm); the recipient itself learns of it from the failed digest (#903).
/// Each recipient's notice is recorded only once it is queued, so a failed send is retried alone;
/// the record lasts as long as the filing stays in `failed/`. Notices carry no expiry, and quote
/// the message only through [`message_excerpt`], which shows its control characters. Returns one
/// row per filing, for the pass report.
fn report_undelivered(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    let routes = direct_routes(state);
    let Some(filings) = probe.undelivered_filings() else {
        return Vec::new();
    };
    let live: BTreeSet<String> = filings
        .iter()
        .map(|filing| format!("{}/{}", filing.agent, filing.id))
        .collect();
    state.quarantines_reported.retain(|key, _| {
        key.strip_prefix(UNDELIVERED_KEY).is_none_or(|rest| {
            rest.split_once("->")
                .is_some_and(|(entry, _)| live.contains(entry))
        })
    });
    let registered = probe.registered_names().unwrap_or_default();
    // Recorded for state compatibility; pre-existing filings are owed their notices too
    // (#2874), batched per sender below rather than skipped.
    let _ = state.delivery_notices.notices_since.get_or_insert(now);
    // A possibly-submitted notice lasts as long as its filing stays in failed/.
    state.delivery_notices.told.retain(|key, _| {
        key.strip_prefix(UNDELIVERED_KEY).is_none_or(|rest| {
            rest.split_once("->")
                .is_some_and(|(entry, _)| live.contains(entry))
        })
    });
    let mut rows = Vec::new();
    // Possibly-submitted notices due this pass, batched per sender: (ledger key, notice
    // text, filed-at, row index). One message per sender carries every due filing's
    // notice, so a first pass over pre-existing filings informs without flooding.
    let mut ps_batches: BTreeMap<String, Vec<(String, String, f64, usize)>> = BTreeMap::new();
    for filing in filings {
        let UndeliveredFiling {
            agent,
            id,
            failed_at,
            path,
            excerpt,
            error,
            sender,
            owner,
            reached_pane,
        } = &filing;
        let entry = format!("{agent}/{id}");
        let age = ((now - failed_at).max(0.0) / 60.0) as u64;
        // A delivery that ended possibly submitted (#2874): its sender is told, with whether the
        // text reached the target pane, so it decides a resend; the coordinator is not, as the
        // recipient's digest (#903) and the misroute notice already cover it there.
        if !agent_queue::text::is_undeliverable(error)
            && !agent_queue::text::is_out_of_attempts(error)
        {
            if sender == agent || !registered.contains(sender.as_str()) {
                continue;
            }
            let key = format!("{UNDELIVERED_KEY}{entry}->{sender}");
            let mut row = json!({"agent": agent, "id": id, "path": path, "sender": sender,
                                 "error": error, "reached_pane": reached_pane, "told": []});
            let told_before = state.delivery_notices.told.contains_key(&key);
            if told_before {
                row["told"] = json!([sender]);
            } else if options.check_only {
                row["due"] = json!([sender]);
            } else {
                let text = possibly_submitted_notice(
                    agent,
                    id,
                    age,
                    excerpt,
                    error,
                    path,
                    reached_pane.as_ref(),
                );
                ps_batches.entry(sender.clone()).or_default().push((
                    key,
                    text,
                    *failed_at,
                    rows.len(),
                ));
            }
            rows.push(row);
            continue;
        }
        // The resend decision comes from the filing's recorded reach verdict (#2875):
        // proven-not resends, proven never does, and unproven — or a filing from
        // before verdicts were recorded — resends only under the same id, whose
        // recheck decides. An undeliverable filing's kind is itself the recorded
        // proof that nothing was typed, so a pre-verdict one keeps the resend
        // guidance its kind earns.
        let (what, kept) = if agent_queue::text::is_out_of_attempts(error) {
            let opening = format!(
                "ran out of delivery attempts and will not be retried: {id}, filed {age} min \
                 ago, beginning \"{excerpt}\". Why: {error}."
            );
            let decision = match reached_pane {
                Some((answer, evidence)) if answer == "yes" => format!(
                    "It reached {agent}'s pane: {evidence}. Do not send it again: a second \
                     copy would duplicate it. `agentctl receipt {agent} {id}` shows it."
                ),
                Some((answer, evidence)) if answer == "unproven" => format!(
                    "Whether it reached {agent}'s pane is unproven: {evidence}. Do not send \
                     it again under a new id; send it again under this same id, which \
                     rechecks arrival before requeueing. `agentctl receipt {agent} {id}` \
                     shows it."
                ),
                Some((_, evidence)) => format!(
                    "It did not reach {agent}'s pane: {evidence}. Send it again under this \
                     same id."
                ),
                None => format!(
                    "This filing does not record whether it reached {agent}'s pane. Do not \
                     send it again under a new id; send it again under this same id, which \
                     rechecks arrival before requeueing. `agentctl receipt {agent} {id}` \
                     shows it."
                ),
            };
            (
                format!("{opening} {decision}"),
                format!(
                    "Its exact text is kept in {} (raw_text, else text).",
                    path.display()
                ),
            )
        } else {
            let decision = match reached_pane {
                Some((answer, evidence)) if answer == "yes" => format!(
                    "It reached {agent}'s pane: {evidence}. Do not send it again: a second \
                     copy would duplicate it. `agentctl receipt {agent} {id}` shows it."
                ),
                Some((answer, evidence)) if answer == "unproven" => format!(
                    "Whether it reached {agent}'s pane is unproven: {evidence}. Do not send \
                     it again under a new id; send it again under this same id, which \
                     rechecks arrival before requeueing. `agentctl receipt {agent} {id}` \
                     shows it."
                ),
                _ => "Nothing of it was typed, and the messages behind it were delivered in \
                     order."
                    .to_owned(),
            };
            let kept = match reached_pane {
                Some((answer, _)) if answer == "yes" || answer == "unproven" => format!(
                    "Its exact text is kept in {} (raw_text, else text).",
                    path.display()
                ),
                _ => format!(
                    "Its exact text is kept in {} (raw_text, else text); fix it and send it \
                     again.",
                    path.display()
                ),
            };
            (
                format!(
                    "was not delivered and will not be retried: {id}, filed {age} min ago, \
                     beginning \"{excerpt}\". Why: {error}. {decision}"
                ),
                kept,
            )
        };
        // The sender is told on its own unless it is the agent itself or the one the
        // coordinator notice reaches anyway (a coordinator that sent it gets one notice).
        let route = routes.route(agent, &BTreeSet::new(), options);
        let mut recipients: Vec<String> = Vec::new();
        if sender != agent
            && registered.contains(sender.as_str())
            && route.as_deref() != Some(sender.as_str())
        {
            recipients.push(sender.clone());
        }
        recipients.push("coordinator".to_owned());
        let mut told = Vec::new();
        let mut errors = Vec::new();
        let mut due = Vec::new();
        for recipient in &recipients {
            let key = format!("{UNDELIVERED_KEY}{entry}->{recipient}");
            if state.quarantines_reported.contains_key(&key) {
                told.push(recipient.clone());
                continue;
            }
            if options.check_only {
                due.push(recipient.clone());
                continue;
            }
            let message_id = format!(
                "agent-watch-undelivered-{:016x}-{recipient}",
                stable_hash(&entry)
            );
            let outcome = if recipient == "coordinator" {
                let text = format!(
                    "[agentctl daemon] a message from {sender} to {agent} {what} {kept}{}",
                    if *owner {
                        " It is one of the owner's chat requests; the chat bridge tells the owner too."
                    } else {
                        ""
                    }
                );
                tell_about(
                    &routes,
                    notifier,
                    agent,
                    &BTreeSet::new(),
                    &text,
                    &message_id,
                    options,
                )
                .map(|_| ())
            } else {
                let text = format!("[agentctl daemon] your message to {agent} {what} {kept}");
                notifier
                    .notify_urgent_with_kind(SendKind::WatcherNotice, recipient, &text, &message_id)
                    .map(|_| ())
            };
            match outcome {
                Ok(()) => {
                    state.quarantines_reported.insert(key, *failed_at);
                    told.push(recipient.clone());
                }
                Err(error) => errors.push(json!({"to": recipient, "error": error.to_string()})),
            }
        }
        let mut row = json!({"agent": agent, "id": id, "path": path, "sender": sender,
                             "error": error, "told": told});
        if !due.is_empty() {
            row["due"] = json!(due);
        }
        if !errors.is_empty() {
            row["errors"] = json!(errors);
        }
        rows.push(row);
    }
    // One message per sender carries every due possibly-submitted notice (#2874): the
    // anti-flood property is the batching, never skipping a pre-existing filing. Each
    // filing's ledger key is recorded once its sender's batch is queued.
    for (sender, items) in ps_batches {
        let keys: Vec<&str> = items.iter().map(|(key, _, _, _)| key.as_str()).collect();
        let text = if items.len() == 1 {
            items[0].1.clone()
        } else {
            let mut text = format!(
                "[agentctl daemon] {} of your messages were filed failed and will not \
                 be retried:",
                items.len()
            );
            for (_, notice, _, _) in &items {
                text.push_str("\n\n");
                text.push_str(notice);
            }
            text
        };
        let message_id = format!(
            "agent-watch-undelivered-{:016x}-{sender}",
            stable_hash(&keys.join("|"))
        );
        match notifier.notify_urgent_with_kind(SendKind::WatcherNotice, &sender, &text, &message_id)
        {
            Ok(_) => {
                for (key, _, failed_at, row_index) in &items {
                    state.delivery_notices.told.insert(key.clone(), *failed_at);
                    rows[*row_index]["told"] = json!([sender]);
                }
            }
            Err(error) => {
                for (_, _, _, row_index) in &items {
                    rows[*row_index]["errors"] =
                        json!([{"to": sender, "error": error.to_string()}]);
                }
            }
        }
    }
    rows
}

/// The agent-watch state directory for `state_dir` (its default when
/// `None`). Pacing reminders and telemetry live here beside the digest
/// state, because this watcher is the one process that reads them back
/// (#3131 message-pacing); the restore watcher's drain writes to the
/// default directory for the same reason.
pub(crate) fn watch_agents_state_dir(state_dir: &Option<PathBuf>) -> Option<PathBuf> {
    state_dir.clone().or_else(|| {
        crate::restore::default_report_dir()
            .and_then(|dir| dir.parent().map(|parent| parent.join("agent-watch")))
    })
}

fn state_paths(options: &WatchAgentsOptions) -> Option<(PathBuf, PathBuf)> {
    let directory = watch_agents_state_dir(&options.state_dir)?;
    Some((
        directory.join("agent-watch-state.json"),
        directory.join("agent-watch.json"),
    ))
}

fn load_state(path: &Path) -> WatchState {
    let read = |path: &Path| -> Option<String> {
        let mut text = String::new();
        File::open(path)
            .ok()?
            .take(1 << 20)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    };
    let mut state: WatchState = read(path)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    state.delivery_notices = read(&path.with_file_name(DELIVERY_NOTICES_FILE))
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    state.state_path = Some(path.to_owned());
    state
}

// What this watch thread has spent publishing JSON files, for the watch
// report's `write_churn` counters (#932): device writes are dominated by
// rewrites of files whose content mostly did not change, so identical
// rewrites are now skipped and counted here beside the ones that did happen.
// Thread-local: one watcher runs per process, and unit tests get their own.
thread_local! {
    pub(crate) static WRITE_BYTES: AtomicU64 = const { AtomicU64::new(0) };
    pub(crate) static FILES_REWRITTEN: AtomicU64 = const { AtomicU64::new(0) };
    pub(crate) static FILES_SKIPPED: AtomicU64 = const { AtomicU64::new(0) };
}

pub(crate) fn write_counts() -> (u64, u64, u64) {
    (
        WRITE_BYTES.with(|value| value.load(Ordering::Relaxed)),
        FILES_REWRITTEN.with(|value| value.load(Ordering::Relaxed)),
        FILES_SKIPPED.with(|value| value.load(Ordering::Relaxed)),
    )
}

fn write_json_file(path: &Path, value: &Value) -> Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| fail("state path has no directory"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| fail(format!("cannot create {}: {error}", directory.display())))?;
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|error| fail(error.to_string()))?;
    bytes.push(b'\n');
    // Skip the whole tempfile + rename + fsync publication when nothing changed:
    // on this host each such rewrite costs far more device write than its bytes.
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        FILES_SKIPPED.with(|value| value.fetch_add(1, Ordering::Relaxed));
        return Ok(());
    }
    let temporary = directory.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("agent-watch"),
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| fail(format!("cannot write {}: {error}", temporary.display())))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| fail(format!("cannot write {}: {error}", temporary.display())))?;
    fs::rename(&temporary, path)
        .map_err(|error| fail(format!("cannot publish {}: {error}", path.display())))?;
    WRITE_BYTES.with(|value| value.fetch_add(bytes.len() as u64, Ordering::Relaxed));
    FILES_REWRITTEN.with(|value| value.fetch_add(1, Ordering::Relaxed));
    crate::agent::sync_directory(directory)
}

/// The `pass-progress.json` path for `watch-agents` with state directory
/// `state_dir` (its default when `None`), beside its `agent-watch.json`.
pub(crate) fn watch_agents_progress_path(state_dir: &Option<PathBuf>) -> Option<PathBuf> {
    let directory = state_dir.clone().or_else(|| {
        crate::restore::default_report_dir()
            .and_then(|dir| dir.parent().map(|parent| parent.join("agent-watch")))
    })?;
    Some(directory.join(crate::restore::PASS_PROGRESS_FILE))
}

/// Run the agent watch: one pass with `once`, otherwise forever, one pass per interval.
pub fn watch_agents(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    clock: &dyn Clock,
    options: &WatchAgentsOptions,
) -> Result<Value> {
    use fs2::FileExt;
    let paths = state_paths(options);
    // Heartbeat from daemon start (#1914), before the single-writer lock and the
    // state load, so a block in startup or before the first pass still shows an
    // advancing heartbeat. If the lock is already held this process exits and
    // its heartbeat freezes; the holder's thread rewrites the file on its tick.
    let progress =
        crate::restore::PassProgress::new(watch_agents_progress_path(&options.state_dir));
    // One watcher per state directory: two writers would take turns overwriting
    // each other's episode memory. The lock is held for the process's lifetime.
    let _lock = match paths.as_ref() {
        Some((state_path, _)) => {
            let directory = state_path.parent().expect("state path has a directory");
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory)
                .map_err(|error| fail(format!("cannot create {}: {error}", directory.display())))?;
            let lock_path = directory.join("agent-watch.lock");
            let lock = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&lock_path)
                .map_err(|error| fail(format!("cannot open {}: {error}", lock_path.display())))?;
            lock.try_lock_exclusive().map_err(|_| {
                fail(format!(
                    "another watch-agents already holds {}; refusing to run a second watcher on the same state",
                    lock_path.display()
                ))
            })?;
            Some(agent_queue::fsio::HeldLock::new(lock))
        }
        None => None,
    };
    let mut state = paths
        .as_ref()
        .map(|(state_path, _)| load_state(state_path))
        .unwrap_or_default();
    // Episode rows already written to the log, as (agent, kind, detail, owed)
    // signatures, so an unchanged episode is logged once, not on every pass (#932).
    let mut logged_episodes: BTreeMap<(String, String, String, bool), ()> = BTreeMap::new();
    loop {
        let now = clock.now();
        progress.begin(now);
        let mut session_follows = Vec::new();
        if !options.check_only {
            for name in &options.auto_recover {
                match notifier.follow_observed_session(name) {
                    Ok(changed) => session_follows.push(json!({"agent":name,"changed":changed})),
                    Err(error) => {
                        log(format_args!("{name} session follow: {error}"));
                        session_follows.push(json!({"agent":name,"error":error.to_string()}));
                    }
                }
            }
        }
        let mut report = watch_agents_once(probe, notifier, &mut state, now, options);
        report["session_follow"] = json!(session_follows);
        // Write churn of this watch process (#932): a spike in device writes
        // should be visible here rather than only in the unit's IO totals.
        {
            let (bytes, rewritten, skipped) = write_counts();
            report["write_churn"] = json!({
                "bytes_written": bytes,
                "files_rewritten": rewritten,
                "files_skipped_unchanged": skipped,
            });
        }
        if !options.check_only {
            report["recovery"] =
                recover_due(&report, notifier, now, options, &direct_routes(&state))?;
        }
        if let Some(error) = report["probe_error"].as_str() {
            log(error);
        }
        if let Some(names) = report["unchecked"]
            .as_array()
            .filter(|names| !names.is_empty())
        {
            let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
            log(format_args!(
                "the pass budget ran out before {} agent(s) were checked: {}",
                names.len(),
                names.join(", ")
            ));
        }
        for row in report["episodes"].as_array().into_iter().flatten() {
            // A notice made but still waiting to be queued says so, so the log never reads as
            // delivered what is still owed.
            let state = if row["reported"] == true {
                ""
            } else if row["owed"] == true {
                " (notice owed, still undelivered)"
            } else {
                continue;
            };
            // Log each unchanged episode once: the same child-done or stalled
            // line re-logged on every ~62 s pass was steady log churn (#932).
            // A change in kind, detail or owed state logs again.
            let signature = (
                row["agent"].as_str().unwrap_or("?").to_string(),
                row["kind"].as_str().unwrap_or("?").to_string(),
                row["detail"].as_str().unwrap_or("").to_string(),
                row["owed"] == true,
            );
            if logged_episodes.insert(signature, ()).is_some() {
                continue;
            }
            log(format_args!(
                "{} {}: {}{state}",
                row["agent"].as_str().unwrap_or("?"),
                row["kind"].as_str().unwrap_or("?"),
                row["detail"].as_str().unwrap_or("")
            ));
        }
        for row in report["hooks_trust"].as_array().into_iter().flatten() {
            log(format_args!(
                "{} hooks trust: {}",
                row["agent"].as_str().unwrap_or("?"),
                row["outcome"].as_str().unwrap_or("")
            ));
        }
        log_failed_sends(&report["notice"]);
        if let Some((state_path, report_path)) = paths.as_ref() {
            if let Err(error) = save_state(&mut state, state_path)
                .and_then(|()| write_json_file(report_path, &report))
            {
                log(error);
            }
        }
        if options.once {
            return Ok(report);
        }
        // Termination ends the watcher at a pass boundary, its state saved (#870
        // agentctl-service-slow-stop): after the pass that was running, or in the sleep after it.
        if !clock.terminated() {
            between_passes(
                probe,
                notifier,
                clock,
                &mut state,
                paths.as_ref().map(|(state_path, _)| state_path.as_path()),
                options,
            );
        }
        if clock.terminated() {
            if let Some((state_path, _)) = paths.as_ref() {
                if let Err(error) = save_state(&mut state, state_path) {
                    log(error);
                }
            }
            log("stopping: termination requested");
            return Ok(report);
        }
    }
}

/// Wait out `--interval` until the next full pass, with a quick check for blocked agents
/// ([`check_blocked`]) every `--blocked-check-seconds` on the way, its state saved to
/// `state_path` whenever it found or sent something. Returns how many quick checks ran.
fn between_passes(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    clock: &dyn Clock,
    state: &mut WatchState,
    state_path: Option<&Path>,
    options: &WatchAgentsOptions,
) -> usize {
    let step = options.blocked_check.as_secs_f64();
    // Measured on the clock, so the time the checks take does not push the next pass back.
    let next_pass = clock.now() + options.interval.as_secs_f64();
    let mut checks = 0;
    while !options.check_only && step > 0.0 && next_pass - clock.now() > step {
        rest(
            probe,
            notifier,
            clock,
            state,
            state_path,
            options.blocked_check,
            options,
        );
        if clock.terminated() {
            return checks;
        }
        checks += 1;
        let Some(row) = check_blocked(probe, notifier, state, clock.now(), options) else {
            continue;
        };
        for found in row["found"].as_array().into_iter().flatten() {
            log(format_args!(
                "{} {}: {} (quick check)",
                found["agent"].as_str().unwrap_or("?"),
                found["kind"].as_str().unwrap_or("?"),
                found["detail"].as_str().unwrap_or("")
            ));
        }
        log_failed_sends(&row["notice"]);
        if let Some(path) = state_path {
            if let Err(error) = save_state(state, path) {
                log(error);
            }
        }
    }
    let left = Duration::from_secs_f64((next_pass - clock.now()).max(0.0));
    if options.check_only {
        clock.sleep(left);
    } else {
        rest(probe, notifier, clock, state, state_path, left, options);
    }
    checks
}

/// Sleep for `duration`, owing status-file requests
/// ([`report_status_requests`]) each time a status file changes on the
/// way and flushing the digest the interval allows, so a new request
/// after a quiet period is told within moments of being written rather
/// than at the next pass, and one inside the interval waits with the
/// other routine lines (#3014).
fn rest(
    probe: &mut dyn Probe,
    notifier: &mut dyn Notifier,
    clock: &dyn Clock,
    state: &mut WatchState,
    state_path: Option<&Path>,
    duration: Duration,
    options: &WatchAgentsOptions,
) {
    let until = clock.now() + duration.as_secs_f64();
    loop {
        let left = Duration::from_secs_f64((until - clock.now()).max(0.0));
        if !probe.wait_for_status_change(clock, left) || clock.terminated() {
            return;
        }
        let now = clock.now();
        let mut row =
            report_status_requests(probe, notifier, state, &BTreeSet::new(), now, options);
        let (notice, sent) = flush_notices(state, notifier, now, options);
        finish_status_rows(&mut row, &sent);
        log_failed_sends(&notice);
        if row["pages"]
            .as_array()
            .is_some_and(|pages| !pages.is_empty())
            || !sent.is_empty()
        {
            if let Some(path) = state_path {
                if let Err(error) = save_state(state, path) {
                    log(error);
                }
            }
        }
    }
}

/// Write the watcher's state, with `inflight` a copy of the oldest unconfirmed batch so an older
/// build run on it retries that batch under its own ID.
fn save_state(state: &mut WatchState, path: &Path) -> Result<()> {
    state.state_path = Some(path.to_owned());
    state.inflight = state.batches.first().cloned();
    let value = serde_json::to_value(&*state).map_err(|error| fail(error.to_string()))?;
    write_json_file(path, &value)?;
    let notices =
        serde_json::to_value(&state.delivery_notices).map_err(|error| fail(error.to_string()))?;
    write_json_file(&path.with_file_name(DELIVERY_NOTICES_FILE), &notices)
}

/// Log each send in a pass's `notice` row (with its `more`) that failed,
/// with its reason and when it is next tried. A finish rides a digest, so
/// its failure is that digest's row, never a second log line.
fn log_failed_sends(notice: &Value) {
    let sends = std::iter::once(notice).chain(notice["more"].as_array().into_iter().flatten());
    for row in sends.filter(|row| row["sent"] == false && row["message_id"].is_string()) {
        let mut line = format!(
            "notice {} not delivered: {}",
            row["message_id"].as_str().unwrap_or("?"),
            row["reason"].as_str().unwrap_or("?")
        );
        if let Some(delay) = row["retry_in_seconds"].as_f64() {
            line.push_str(&format!(
                "; failure {}, next try in {} s",
                row["failures"].as_u64().unwrap_or(0),
                delay.round()
            ));
        }
        log(line);
    }
}

/// Read the transcript one status row points at (#2841). The pinned
/// process is trusted only once a work sample checked its start time;
/// callers that have no sample still get session/cwd/home hints.
pub(crate) fn transcript_for_row(
    row: &Value,
    work: Option<&crate::work_state::WorkSample>,
    proc_view: &crate::work_state::PassProc,
    cache: &crate::harness::transcript::Cache,
) -> Option<Activity> {
    let identity = if row["harness_identity"].is_object() {
        &row["harness_identity"]
    } else {
        &row["custom_process_identity"]
    };
    row["harness"]
        .as_str()
        .and_then(crate::harness::adapter)
        .and_then(|adapter| {
            let pid = work
                .and(identity["pid"].as_u64())
                .and_then(|pid| u32::try_from(pid).ok());
            let home = pid
                .and_then(|pid| crate::work_state::ProcView::environ(proc_view, pid))
                .and_then(|entries| {
                    entries
                        .iter()
                        .find_map(|entry| entry.strip_prefix("HOME=").map(PathBuf::from))
                })
                .or_else(|| row["runtime_home"].as_str().map(PathBuf::from))
                .or_else(crate::harness::home);
            let session = row["launch_spec"]["native_session"]["value"]
                .as_str()
                .or_else(|| row["native_session"]["value"].as_str())
                .or_else(|| row["session_value"].as_str());
            crate::harness::transcript::read_cached(
                adapter,
                &crate::harness::transcript::Hints {
                    session,
                    cwd: row["cwd"].as_str().map(Path::new),
                    home: home.as_deref(),
                    pid,
                    proc: Some(proc_view),
                },
                Some(cache),
            )
        })
}

/// Agents checked at once in a pass. A check is mostly waiting on Herdr, and a loaded server
/// can take seconds to read one busy pane's scrollback.
const PASS_WORKERS: usize = 8;
/// The longest any one Herdr call may run in a pass: Herdr's usual control timeout.
pub const PASS_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest the pass's one `agentcloudctl list` may run (it unpacks itself first, so it is
/// given longer than a Herdr call), and never past the pass's budget.
const PASS_CLOUD_TIMEOUT: Duration = Duration::from_secs(30);
/// The status of an agent the pass ran out of time to check: it is reported as unchecked, and
/// its episodes neither advance nor end.
const UNCHECKED: &str = "unchecked";

/// The recent screen last read of an idle agent, with what it was read under: while the agent
/// stays idle in the same pane, at the bottom, with the same visible rows, nothing new can have
/// reached its screen, so the costly recent read is not repeated. The record token is part of
/// that key, because the screen is evidence: a successor can take the same name and pane and
/// show the same visible rows, and it must never inherit its predecessor's verdict as proof.
/// A row that names no token therefore keeps no screen at all.
#[derive(Clone)]
struct KeptScreen {
    pane: String,
    status: String,
    visible: u64,
    token: String,
    recent: String,
}

impl KeptScreen {
    /// Whether this screen still answers for a lane checked under
    /// `token`, in `pane`, at `status`, with `visible` rows.
    fn answers_for(&self, pane: &str, status: &str, visible: u64, token: Option<&str>) -> bool {
        self.pane == pane
            && self.status == status
            && self.visible == visible
            && token == Some(self.token.as_str())
    }
}

/// One agent's check, made on a pool thread.
struct Checked {
    row: Value,
    observation: Option<Observation>,
    kept: Option<KeptScreen>,
    /// The screen came from the last pass, not from Herdr.
    reused: bool,
    /// For the designated coordinator only: its harness and recent screen, read
    /// for the blocked-prompt check (#1158); it gets no ordinary observation.
    coordinator_screen: Option<(Option<String>, String)>,
    coordinator_observation: Option<Observation>,
}

/// What one checked lane is to this pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckRole {
    /// The designated coordinator: no episodes, and its screen is
    /// read for the blocked-prompt check alone.
    Coordinator,
    /// Watched in the ordinary way.
    Ordinary,
    /// Paused: observed so a finish can be stamped, and for
    /// nothing else.
    FinishOnly,
    /// Nobody can judge this lane from a screen or a log now.
    Unwatched,
}

/// Whether a status row names a lane a check can read at all,
/// pausing aside. The exclusions that stay are the ones where the
/// evidence itself can't be trusted, not the ones where watching
/// would merely be unwelcome: a move-pending lane's pane identity
/// is exactly what's in doubt, and its row says `unknown` with a
/// probe error, which would read as a dead harness; a turnover
/// stops and restarts the wrapper on purpose, with a handoff still
/// to come, so the log's last verdict isn't the lane's last word;
/// and an active takeover has its owner at an interactive keyboard
/// the headless log knows nothing about. A takeover that needs
/// handback is watched, as it always was, because nothing serves
/// its queue until then.
fn row_checkable(row: &Value) -> bool {
    row["move_pending"] != true
        && (row["record_error"] == true
            || (matches!(row["lifecycle"].as_str(), Some("running" | "starting"))
                && row["adapter"].as_str() != Some("agentcloud")
                && row["agent_status"] != "turning-over"
                && (row["agent_status"] != "taken-over" || row["takeover_needs_handback"] == true)))
}

/// The role `row` takes this pass, given the coordinator the
/// registry's designation resolves to now. A configured
/// `--coordinator` never enters here: it overrides the notice sink
/// alone (design:219), so a stale flag can't exempt a former
/// coordinator from ever finishing. An unresolved designation names
/// nobody, for the same reason in the other direction: the name it
/// carries belongs to a generation that's gone, and a fresh lane
/// reusing it is an ordinary lane that finishes like any other and
/// never reaches the health sweep as a turnover candidate. Notices
/// still sink to the configured name meanwhile, because a sink needs
/// a recipient even when the role has nobody.
fn check_role(row: &Value, designated: Option<&str>) -> CheckRole {
    if designated.is_some() && row["name"].as_str() == designated {
        return CheckRole::Coordinator;
    }
    if !row_checkable(row) {
        return CheckRole::Unwatched;
    }
    if row["paused"] == true {
        CheckRole::FinishOnly
    } else {
        CheckRole::Ordinary
    }
}

/// Whether a status row's probe error proved its lane gone. A
/// headless `dead` is the wrapper proved not running, where
/// `unreachable` is every other socket failure. An interactive lane
/// needs the backend to have named this row's own pane, tab, or
/// workspace missing, by the client's bound reading of Herdr's codes
/// and tmux's words: panes close around a live lane all the time, and
/// a refusal that names a neighbour, or nobody at all, says nothing
/// about the lane this row describes. The session scan skips a
/// missing neighbour at the resolver too, so the ordinary close
/// never reaches a row; this is the second lock, for every other
/// stage that can fold an error into one. Anything else — a timeout,
/// a refused recipient, a session scan that found no match, a server
/// that didn't answer — is a lane nobody could read, however long
/// it's been answering that way.
fn proved_gone(row: &Value) -> bool {
    if row["agent_status"] == "dead" {
        return true;
    }
    let Some(error) = row["probe_error"].as_str() else {
        return false;
    };
    crate::client::missing_target_is(
        error,
        row["pane_id"].as_str(),
        row["tab_id"].as_str(),
        row["workspace_id"].as_str(),
    )
}

/// What one pass proved about the terminal server itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalServer {
    /// Somebody answered, or nobody ordinary was checked: lanes
    /// stand or fall on their own evidence.
    Judged,
    /// Every ordinary lane was gone and no unpaused lane went
    /// unchecked, so the server, not every harness, is gone.
    Down,
    /// Every ordinary lane checked was gone, but the budget cut an
    /// unpaused lane that might have answered.
    Unjudged,
}

/// Judge the terminal server from the lanes a pass checked and
/// the ones its budget cut, by the rows that name each lane's
/// adapter. Finish-only lanes don't decide this either way,
/// checked or not: one paused lane gone on its own isn't a down
/// server, one answering doesn't make an all-gone team healthy,
/// and one the budget cut can't suppress the judgement either —
/// pausing is exactly the decision that a lane may sit
/// unexamined, so it holds no evidence the pass is missing. An
/// unpaused lane the budget cut does hold some, so that pass is
/// unjudged rather than down, and no dead stamp lands on it.
///
/// A headless lane holds no evidence either, whichever way it
/// answers, because its wrapper never needed the terminal server:
/// one live wrapper mustn't keep an all-gone interactive team
/// reading as judged, and a headless lane gone or cut says nothing
/// about Herdr. The adapter comes from the row rather than the
/// observation's headless view, since a wrapper that's gone — or
/// one whose log nobody could prove belongs to the record — is
/// observed with no view at all, which is exactly the lane a view
/// test would count as interactive. A record-error row holds no
/// evidence either: it names no adapter, so excluding headless
/// lanes left one corrupt record counting as the sole ordinary
/// lane beside live wrappers, and a healthy team read as a down
/// terminal server.
fn terminal_server_judgement(
    rows: &[Value],
    observations: &[Observation],
    unchecked: &[usize],
) -> TerminalServer {
    let no_evidence = |row: &Value| {
        row["adapter"].as_str() == Some(crate::headless::ADAPTER) || row["record_error"] == true
    };
    let ordinary: Vec<&Observation> = observations
        .iter()
        .filter(|observation| !observation.finish_only)
        .filter(|observation| {
            !rows
                .iter()
                .find(|row| row["name"].as_str() == Some(&observation.name))
                .is_some_and(no_evidence)
        })
        .collect();
    let gone = ordinary
        .iter()
        .filter(|observation| observation.status == "gone")
        .count();
    let unchecked_unpaused = unchecked
        .iter()
        .filter(|&&index| rows[index]["paused"] != true && !no_evidence(&rows[index]))
        .count();
    if ordinary.is_empty() || gone < ordinary.len() {
        TerminalServer::Judged
    } else if unchecked_unpaused == 0 {
        TerminalServer::Down
    } else {
        TerminalServer::Unjudged
    }
}

/// The production probe: one registry, read through Herdr. The designated
/// coordinator itself, cloud sessions viewed through a terminal, and records that are not
/// running are not watched ordinarily, and a paused lane is observed only so a finish
/// can be stamped; a `launch_failed` record was already reported by `start`.
/// The coordinator's screen is still read, for the blocked-prompt check alone
/// (#1158 coordinator-never-blocks): it gets no episodes and no other judgement.
///
/// A pass checks only records that are running or starting (#571
/// watch-agents-scale), paused ones included for that one judgement: the rest are
/// judged from the record alone. Up to [`PASS_WORKERS`]
/// agents are checked at once; Herdr's read-only answers are kept for the pass (see
/// [`crate::client::HerdrClient::snapshotting`]), and so are `/proc`'s process and lock
/// tables. A pass that reaches its budget reports the agents it had no time for as unchecked
/// instead of reporting nothing.
pub struct ManagedProbe<'a, A: ManagedApi + ?Sized> {
    /// The observer: in production a snapshotting client a pass budget cancels.
    client: &'a A,
    /// The queue drain's client, outside the observer's snapshot and budget
    /// (#2834 agentctl-delivery-lag).
    drain_client: &'a A,
    registry: PathBuf,
    coordinator: String,
    budget: Option<Duration>,
    verbose: bool,
    /// Keep idle agents' screens for the next pass (off for a single pass, which has none).
    keep_screens: bool,
    screens: BTreeMap<String, KeptScreen>,
    /// Transcripts read in earlier passes, reread only when they change.
    transcripts: crate::harness::transcript::Cache,
    /// The agents whose screens the last pass read, for the quick check between passes, in the
    /// order the next quick check reads them.
    screened: Vec<String>,
    /// The agent-teams state directory whose declarations, notices and outbox each pass reads.
    teams_state: PathBuf,
    /// The watch on the status files' directory, once a configuration names one that exists.
    status_watch: Option<status_requests::DirectoryWatch>,
    /// The coordinator's latest read screen (agent, harness, screen) for
    /// [`Probe::coordinator_screen`]; refreshed by each pass and quick check.
    coordinator_latest: Option<(String, Option<String>, String)>,
    coordinator_observation_latest: Option<Observation>,
    /// This pass's narrow roster for bridge route proof (#3059),
    /// kept even when the pass ends in the all-gone error.
    bridge_roster: Vec<BridgeRosterFact>,
    cloud_health_latest: Vec<Value>,
    cloud_cursor: usize,
    /// This pass's control view and the rows reachability came from,
    /// so the view rebuilt after finished stamps keeps the same
    /// answer about who could be probed.
    control_latest: Option<ControlFacts>,
    pass_rows: Vec<Value>,
    /// The coordinator the registry's designation resolved to when
    /// this pass began, read before any check so the watched set
    /// follows the designation rather than the configured sink.
    /// `None` is no designation, or one nobody can resolve: the role
    /// is empty then, and `coordinator` above stays what it always
    /// was, the configured notice sink alone.
    designated_latest: Option<String>,
    /// Whether the last pass couldn't judge the terminal server, in
    /// [`Probe::terminal_server_unjudged`]'s terms.
    terminal_unjudged_latest: bool,
}

impl<'a, A: ManagedApi + ?Sized> ManagedProbe<'a, A> {
    /// Watch `registry` through `client`, with `coordinator` as the notice sink
    /// (the registry's designation decides who is exempt from episodes, and its
    /// screen is still read for the blocked-prompt check, #1158), and drain
    /// its queues through `drain_client`. The drain client must not share the
    /// observer's pass deadline or snapshot: a budget observation spent must
    /// cancel no typing (#2834 agentctl-delivery-lag).
    pub fn new(client: &'a A, drain_client: &'a A, registry: &Path, coordinator: &str) -> Self {
        Self {
            client,
            drain_client,
            registry: registry.to_owned(),
            coordinator: coordinator.to_owned(),
            budget: None,
            verbose: false,
            keep_screens: true,
            screens: BTreeMap::new(),
            transcripts: crate::harness::transcript::Cache::default(),
            screened: Vec::new(),
            teams_state: crate::subagents::agent_teams_state_dir(),
            status_watch: None,
            coordinator_latest: None,
            coordinator_observation_latest: None,
            bridge_roster: Vec::new(),
            cloud_health_latest: Vec::new(),
            cloud_cursor: 0,
            control_latest: None,
            pass_rows: Vec::new(),
            designated_latest: None,
            terminal_unjudged_latest: false,
        }
    }

    /// The designation as it stands now: the record it resolves to,
    /// and nothing else. The name an unresolved designation carries
    /// is deliberately not read, because that name can already
    /// belong to a fresh lane, and neither is the configured
    /// coordinator, which is the notice sink alone.
    ///
    /// A proved absence and a failed read stay apart, which is what
    /// makes this survive a merge with a proved `designation()`
    /// probe beside it. `Ok(None)` is fresh evidence that the role
    /// is empty, so ordinary lanes finish and their reports go to an
    /// eligible ancestor or the unowned marker, exactly as the
    /// transaction re-judges under its locks. An error is no
    /// evidence at all: the cached designation and coordinator
    /// screen are dropped, and the caller stops rather than checking
    /// anyone, so no health state moves on a stale root and nothing
    /// stamps or rehomes on one either. Notices already owed still
    /// flush to their recipients and the configured sink, because a
    /// sink was never the role.
    fn read_designation(&mut self, manager: &ManagedAgents<'_, A>) -> Result<()> {
        match manager.designated_coordinator() {
            Ok(designated) => {
                self.set_designated(designated);
                Ok(())
            }
            Err(error) => {
                self.set_designated(None);
                Err(error)
            }
        }
    }

    /// The one place the cached designation moves, caches and all.
    /// A move drops the cached screen beside a loss: the screen and
    /// observation name whichever lane held the role when a pass last
    /// read them, so keeping either through a handover would page
    /// the owner about the old coordinator under the new one's name
    /// until a later pass happened to refill them. Nobody designated
    /// clears them too, changed or not, because a failed read lands
    /// here as well and no screen outlives the role it was read for.
    /// The rebuild after a pass's stamps goes through here for the
    /// same reason the pass's opening read does. Assigning the name
    /// alone there left the old coordinator's screen standing for
    /// the rest of that pass, and the next read saw the new name
    /// already cached, so it wouldn't clear the screen then either
    /// while the new coordinator couldn't be read.
    fn set_designated(&mut self, designated: Option<String>) {
        if designated.is_none() || designated != self.designated_latest {
            self.coordinator_latest = None;
            self.coordinator_observation_latest = None;
        }
        self.designated_latest = designated;
    }

    /// Read agent-teams declarations, notices and the outbox from `teams_state` instead of the
    /// agent-teams default state directory.
    #[must_use]
    pub fn with_teams_state(mut self, teams_state: &Path) -> Self {
        self.teams_state = teams_state.to_owned();
        self
    }

    /// End each pass's checks after `budget` (`None`: no limit), and, when `verbose`, say on
    /// standard error what each check found and how long it took.
    #[must_use]
    pub fn with_budget(mut self, budget: Option<Duration>, verbose: bool) -> Self {
        self.budget = budget;
        self.verbose = verbose;
        self
    }

    /// Whether a pass keeps idle agents' screens for the next one; a watcher that runs one
    /// pass (`--once`) has no next pass, so it skips the extra visible read that keeping needs.
    #[must_use]
    pub fn keeping_screens(mut self, keep: bool) -> Self {
        self.keep_screens = keep;
        self
    }

    /// One control view as the pass reads it: the designation the
    /// view carries, every node's coordination facts, its recorded
    /// manager, and where the role walk would tell about it.
    /// Reachability comes from this pass's rows, since a manager who
    /// couldn't be probed keeps its reports while the walk skips past
    /// it for one notice.
    fn build_control_facts(&self, manager: &ManagedAgents<'_, A>) -> Result<ControlFacts> {
        let (mut nodes, designated, registry) = manager.control_view()?;
        // Journal pins aren't read here. The stamp transaction
        // and the clear re-read them under their locks and fail
        // closed on a journal nobody can read, so a pass snapshot
        // could only be staler than the judgement that writes.
        for node in &mut nodes {
            if let Some(row) = self
                .pass_rows
                .iter()
                .find(|row| row["name"] == node.name.as_str())
            {
                node.reachable = node.reachable
                    && row["paused"] != true
                    && !(row["agent_status"] == "unknown" && !row["probe_error"].is_null());
            }
        }
        let facts = nodes
            .iter()
            .map(|node| {
                // The recorded edge, resolved by token as the control
                // layer resolves it. A foreign edge isn't this
                // registry's to judge, so it names nobody here.
                let recorded = node
                    .managed_by
                    .as_ref()
                    .filter(|edge| Path::new(&edge.registry) == registry);
                let manager_node = recorded.and_then(|edge| {
                    nodes
                        .iter()
                        .find(|other| other.name == edge.agent && other.answers_to(&edge.token))
                        .or_else(|| nodes.iter().find(|other| other.answers_to(&edge.token)))
                });
                let parked_manager = node
                    .parked
                    .as_ref()
                    .and_then(|parked| parked.previous_managed_by.as_ref())
                    .filter(|edge| Path::new(&edge.registry) == registry)
                    .and_then(|edge| {
                        nodes
                            .iter()
                            .find(|other| other.name == edge.agent && other.answers_to(&edge.token))
                            .or_else(|| nodes.iter().find(|other| other.answers_to(&edge.token)))
                    })
                    .map(|other| other.name.clone());
                ControlFact {
                    name: node.name.clone(),
                    token: node.token.clone(),
                    lifecycle: node.lifecycle.clone(),
                    standing: node.standing,
                    parked_review_at: node.parked.as_ref().map(|parked| parked.review_at),
                    finished: node.finished.clone(),
                    departing: node.departing,
                    recorded_manager: manager_node.map(|other| other.name.clone()),
                    parked_manager,
                    recorded_manager_absent: recorded
                        .filter(|_| manager_node.is_none())
                        .map(|edge| edge.agent.clone()),
                    recipient: controller_of(&nodes, &registry, designated.as_deref(), &node.name),
                }
            })
            .collect();
        Ok(ControlFacts {
            designated,
            nodes: facts,
        })
    }

    fn progress(&self, line: &str) {
        if self.verbose {
            log(line);
        }
    }

    /// Check one running agent: its status, and, for an agent the watcher judges, its screen,
    /// the work under its harness, and its progress metric. `None` once the pass is out of
    /// time: a check that straddled the deadline may have had calls cancelled, and a cancelled
    /// call must not read as a dead agent.
    fn check(
        &self,
        manager: &ManagedAgents<'_, A>,
        row: &Value,
        proc_view: &crate::work_state::PassProc,
        deadline: Option<Instant>,
    ) -> Option<Checked> {
        let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if expired() {
            return None;
        }
        let name = row["name"].as_str().unwrap_or_default().to_owned();
        let row = manager.watch_status(&name, &mut crate::subagents::FleetCache::new());
        // The row just read carries the token beside the status the
        // screen is about to be judged under, and the observation
        // keeps it: a control view built after every check could
        // name a successor instead.
        let role = check_role(&row, self.designated_latest.as_deref());
        let is_coordinator = role == CheckRole::Coordinator;
        let live = row["paused"] != true && row_checkable(&row);
        let watched = matches!(role, CheckRole::Ordinary | CheckRole::FinishOnly);
        if !watched {
            // The coordinator gets no episodes, but its screen is still read for
            // the one check that is about it (#1158): a prompt it is parked on.
            // A headless coordinator has no TUI screen to park on.
            let (coordinator_screen, kept, reused) = if is_coordinator
                && live
                && row["adapter"].as_str() != Some(crate::headless::ADAPTER)
                && !(row["agent_status"] == "unknown" && !row["probe_error"].is_null())
            {
                let status = row["agent_status"].as_str().unwrap_or("unknown");
                let harness = row["harness"].as_str().map(str::to_owned);
                let (screen, kept, reused) = self.screen(
                    manager,
                    &name,
                    status,
                    row["token"].as_str().filter(|token| !token.is_empty()),
                );
                (screen.map(|screen| (harness, screen)), kept, reused)
            } else {
                (None, None, false)
            };
            let coordinator_observation = is_coordinator.then(|| {
                // Lightweight (#3100): screen, transcript and queue only, no
                // progress command; a stopped or unknown coordinator is a
                // gone row, never absent.
                let queue = row["queue"]
                    .as_str()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.registry.join("agents").join(&name).join("queue"));
                Observation {
                    name: name.clone(),
                    status: coordinator_health_status(&row, live),
                    screen: coordinator_screen
                        .as_ref()
                        .map(|(_, screen)| screen.clone()),
                    has_delivered: queue_has_entries(&queue, "processed"),
                    has_pending: ["pending", "inflight"]
                        .iter()
                        .any(|field| row[field].as_array().is_some_and(|v| !v.is_empty())),
                    detail: row["probe_error"].as_str().unwrap_or_default().to_owned(),
                    recipient: None,
                    backlog: crate::turn_state::backlog(&queue, SystemClock.now(), None),
                    work: None,
                    progress: None,
                    harness: row["harness"].as_str().map(str::to_owned),
                    transcript: (live && row["adapter"].as_str() != Some(crate::headless::ADAPTER))
                        .then(|| transcript_for_row(&row, None, proc_view, &self.transcripts))
                        .flatten(),
                    // #3091 review: the coordinator gets the same
                    // event-log view a lane does, so the sweep can see
                    // its typed failures. Episodes still skip it; the
                    // sweep's coordinator notice is its surface.
                    headless: (live && row["adapter"].as_str() == Some(crate::headless::ADAPTER))
                        .then(|| {
                            let events = row["event_log"].as_str().map_or_else(
                                || {
                                    crate::headless::events::directory(
                                        &agent_queue::registry::directory(&self.registry, &name)
                                            .unwrap_or_else(|_| {
                                                agent_queue::registry::current_directory(
                                                    &self.registry,
                                                    &name,
                                                )
                                            }),
                                    )
                                },
                                PathBuf::from,
                            );
                            crate::headless::watch::read_or_unreadable(&events)
                        }),
                    standing: false,
                    pinned: row["pinned"] == true,
                    record_token: row["token"].as_str().map(str::to_owned),
                    finish_only: false,
                    proved_gone: proved_gone(&row),
                }
            });
            return (!expired()).then_some(Checked {
                row,
                observation: None,
                kept,
                reused,
                coordinator_screen,
                coordinator_observation,
            });
        }
        let headless = row["adapter"].as_str() == Some(crate::headless::ADAPTER);
        // A headless agent's wrapper answers for it: a dead or unreachable wrapper is gone.
        let gone = (row["agent_status"] == "unknown"
            || (headless && matches!(row["agent_status"].as_str(), Some("dead" | "unreachable"))))
            && !row["probe_error"].is_null();
        let status = row["agent_status"].as_str().unwrap_or("unknown").to_owned();
        // A headless agent has no screen; its event log stands in for one (#589).
        let (screen, kept, reused) = if gone || headless {
            (None, None, false)
        } else {
            self.screen(
                manager,
                &name,
                &status,
                row["token"].as_str().filter(|token| !token.is_empty()),
            )
        };
        let mut observation = self.observation(row.clone(), name, gone, screen, proc_view);
        observation.finish_only = role == CheckRole::FinishOnly;
        (!expired()).then_some(Checked {
            row,
            observation: Some(observation),
            kept,
            reused,
            coordinator_screen: None,
            coordinator_observation: None,
        })
    }

    /// The agent's recent screen, the screen to keep for the next pass, and whether the screen
    /// was kept from the last pass rather than read.
    fn screen(
        &self,
        manager: &ManagedAgents<'_, A>,
        name: &str,
        status: &str,
        token: Option<&str>,
    ) -> (Option<String>, Option<KeptScreen>, bool) {
        // Only an idle or finished agent's screen holds still long
        // enough to be worth keeping, and only under a token: the
        // generation is part of the key, so a successor in the same
        // pane never reuses (or leaves) its predecessor's screen.
        let visible = (self.keep_screens && token.is_some() && matches!(status, "idle" | "done"))
            .then(|| manager.watch_visible(name, SCREEN_LINES).ok())
            .flatten()
            .filter(|(pane, _)| self.client.pane_at_bottom(pane))
            .map(|(pane, text)| (pane, stable_hash(&text)));
        if let (Some((pane, visible)), Some(kept)) = (visible.as_ref(), self.screens.get(name)) {
            if kept.answers_for(pane, status, *visible, token) {
                return (Some(kept.recent.clone()), Some(kept.clone()), true);
            }
        }
        let recent = manager.watch_read(name, SCREEN_LINES).ok();
        let kept = match (visible, recent.as_ref(), token) {
            (Some((pane, visible)), Some(recent), Some(token)) => Some(KeptScreen {
                pane,
                status: status.to_owned(),
                visible,
                token: token.to_owned(),
                recent: recent.clone(),
            }),
            _ => None,
        };
        (recent, kept, false)
    }

    fn observation(
        &self,
        row: Value,
        name: String,
        gone: bool,
        screen: Option<String>,
        proc_view: &crate::work_state::PassProc,
    ) -> Observation {
        let directory = || {
            agent_queue::registry::directory(&self.registry, &name)
                .unwrap_or_else(|_| agent_queue::registry::current_directory(&self.registry, &name))
        };
        let queue = row["queue"]
            .as_str()
            .map_or_else(|| directory().join("queue"), PathBuf::from);
        let now = SystemClock.now();
        let headless =
            (row["adapter"].as_str() == Some(crate::headless::ADAPTER) && !gone).then(|| {
                let events = row["event_log"].as_str().map_or_else(
                    || crate::headless::events::directory(&directory()),
                    PathBuf::from,
                );
                crate::headless::watch::read_or_unreadable(&events)
            });
        let started = match &headless {
            Some(view) => view.busy_since,
            None => screen.as_deref().and_then(|screen| {
                crate::turn_state::turn_age(&crate::turn_state::read_screen(screen), None)
                    .map(|age| now - age)
            }),
        };
        let backlog = crate::turn_state::backlog(&queue, now, started);
        // The pinned harness process (a custom-pane harness such as Muse is pinned as its
        // custom process), checked against its start time so a reused PID is never read as
        // the agent.
        let identity = if row["harness_identity"].is_object() {
            &row["harness_identity"]
        } else {
            &row["custom_process_identity"]
        };
        let work = match (gone, identity["pid"].as_u64()) {
            (false, Some(pid)) => u32::try_from(pid).ok().and_then(|pid| {
                crate::work_state::sample(proc_view, pid, identity["starttime_ticks"].as_u64())
            }),
            _ => None,
        };
        let harness = row["harness"].as_str().map(str::to_owned);
        let transcript = if gone || headless.is_some() {
            None
        } else {
            transcript_for_row(&row, work.as_ref(), proc_view, &self.transcripts)
        };
        let progress = match crate::progress_metric::load(&self.registry, &name) {
            Ok(Some(declaration)) => {
                let cwd = row["cwd"]
                    .as_str()
                    .map_or_else(|| self.registry.clone(), PathBuf::from);
                Some(crate::progress_metric::read(&declaration, &cwd))
            }
            Ok(None) => None,
            Err(error) => Some(crate::progress_metric::Reading {
                error: Some(error.to_string()),
                window_seconds: f64::INFINITY,
                source: crate::progress_metric::path(&self.registry, &name)
                    .display()
                    .to_string(),
                ..crate::progress_metric::Reading::default()
            }),
        };
        Observation {
            detail: if row["record_error"] == true {
                format!(
                    "record could not be read: {}",
                    row["probe_error"].as_str().unwrap_or("unknown error")
                )
                .chars()
                .take(200)
                .collect()
            } else if gone {
                row["probe_error"]
                    .as_str()
                    .unwrap_or("unreachable")
                    .chars()
                    .take(200)
                    .collect()
            } else {
                String::new()
            },
            status: if gone {
                "gone".to_owned()
            } else {
                row["agent_status"].as_str().unwrap_or("unknown").to_owned()
            },
            screen,
            has_delivered: queue_has_entries(&queue, "processed"),
            has_pending: ["pending", "inflight"].iter().any(|field| {
                row[field]
                    .as_array()
                    .is_some_and(|values| !values.is_empty())
            }),
            recipient: None,
            backlog,
            work,
            progress,
            harness,
            transcript,
            headless,
            standing: row["standing"] == true,
            // Flat records carry it top-level, nested ones in extensions.
            pinned: row["pinned"] == true || row["extensions"]["pinned"] == true,
            record_token: row["token"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
            finish_only: false,
            proved_gone: gone && proved_gone(&row),
            name,
        }
    }
}

/// Run `job` on every item, at most `workers` at once, keeping the items' order. A thread the
/// system refuses (a process limit under load) leaves the remaining items to the threads that
/// started, or to this one.
fn bounded_map<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    job: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<R>>> =
        items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let work = || loop {
        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(item) = items.get(index) else {
            break;
        };
        let result = job(item);
        *results[index].lock().expect("result lock poisoned") = Some(result);
    };
    std::thread::scope(|scope| {
        for _ in 1..workers.clamp(1, items.len().max(1)) {
            if std::thread::Builder::new()
                .spawn_scoped(scope, work)
                .is_err()
            {
                break;
            }
        }
        work();
    });
    results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .expect("result lock poisoned")
                .expect("every item ran")
        })
        .collect()
}

fn queue_has_entries(queue: &Path, child: &str) -> bool {
    fs::read_dir(queue.join(child)).is_ok_and(|mut entries| entries.next().is_some())
}

/// The queue directory of every registered agent, by name.
fn agent_queues(registry: &Path) -> Vec<(String, PathBuf)> {
    agent_queue::registry::names(registry)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| {
            let directory = agent_queue::registry::directory(registry, &name).ok()?;
            Some((name, directory.join("queue")))
        })
        .collect()
}

/// Every archived generation's queue, by the name its record carries (#2874): a stopped
/// agent's filings and set-asides still owe their senders notices, and no live drain
/// will ever report them. A record this build cannot read names nothing and is skipped.
fn archived_agent_queues(registry: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(registry.join("archive")) else {
        return Vec::new();
    };
    let mut queues = Vec::new();
    for entry in entries.flatten() {
        let directory = entry.path();
        let Ok(Value::Object(record)) =
            crate::agent::read_private_json(&directory.join("agent.json"))
        else {
            continue;
        };
        let Some(name) = record.get("name").and_then(Value::as_str) else {
            continue;
        };
        queues.push((name.to_owned(), directory.join("queue")));
    }
    queues.sort();
    queues
}

/// Whether a queued record was ever typed toward its pane, for a stranded notice's
/// resend decision (#2874).
fn ever_typed_record(document: &serde_json::Map<String, Value>) -> bool {
    ["stranded_at", "typed_as", "paste_started_at", "paste_label"]
        .iter()
        .any(|key| document.contains_key(*key))
}

/// The JSON records directly in `directory`, with their modification times.
fn queue_records(directory: &Path) -> Vec<(PathBuf, SystemTime)> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect()
}

/// A queue record's ID: its `id` field, else its file name.
fn record_id(path: &Path, document: &serde_json::Map<String, Value>) -> String {
    document
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| path.file_stem()?.to_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The first line of a queued message after its sender header, cut to 120 characters.
fn message_excerpt(text: &str) -> String {
    // Shown under the queue's text rule, so a notice never carries the control characters of
    // the message it quotes (#2804).
    let shown = agent_queue::text::show_controls(text);
    let mut lines = shown.text.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().unwrap_or_default();
    let line = if crate::sender_header::parse(first).is_some() {
        lines.next().unwrap_or(first)
    } else {
        first
    };
    let mut excerpt: String = line.trim().chars().take(120).collect();
    if line.trim().chars().count() > 120 {
        excerpt.push('…');
    }
    excerpt
}

impl<A: ManagedApi + ?Sized> Probe for ManagedProbe<'_, A> {
    fn masked_processes(&mut self) -> Vec<MaskedProcess> {
        let Ok(manager) = ManagedAgents::new(self.client, &self.registry) else {
            return Vec::new();
        };
        let mut hits = Vec::new();
        for (agent, masked, roots) in manager.masked_scope() {
            hits.extend(session_masked_processes(&agent, &roots, &masked));
        }
        hits
    }
    fn registered_names(&mut self) -> Option<BTreeSet<String>> {
        agent_queue::registry::names(&self.registry)
            .ok()
            .map(|names| names.into_iter().collect())
    }
    fn queued_senders(&mut self, agent: &str) -> Vec<(String, String, String)> {
        let Ok(directory) = agent_queue::registry::directory(&self.registry, agent) else {
            return Vec::new();
        };
        let queue = directory.join("queue");
        let mut found = Vec::new();
        for lane in ["inbox", "inbox.v2"] {
            for (path, _) in queue_records(&queue.join(lane)) {
                let Ok(Value::Object(document)) = crate::agent::read_private_json(&path) else {
                    continue;
                };
                let text = document.get("text").and_then(Value::as_str).unwrap_or("");
                let Some(header) = text.lines().next().and_then(crate::sender_header::parse) else {
                    continue;
                };
                found.push((record_id(&path, &document), header.sender, header.route));
            }
        }
        found
    }
    fn waiting_owner_prompts(&mut self) -> Vec<WaitingOwnerPrompt> {
        let mut found = Vec::new();
        for (agent, queue) in agent_queues(&self.registry) {
            for lane in ["inbox", "inbox.v2"] {
                for (path, _) in queue_records(&queue.join(lane)) {
                    let Ok(Value::Object(document)) = crate::agent::read_private_json(&path) else {
                        continue;
                    };
                    let id = record_id(&path, &document);
                    if !crate::agent::owner_prompt(&id, &document) {
                        continue;
                    }
                    let Some(queued_at) = document.get("queued_at").and_then(Value::as_f64) else {
                        continue;
                    };
                    found.push(WaitingOwnerPrompt {
                        agent: agent.clone(),
                        id,
                        queued_at,
                        reason: document
                            .get("delivery_error")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    });
                }
            }
        }
        found
    }

    fn undelivered_filings(&mut self) -> Option<Vec<UndeliveredFiling>> {
        // Live queues and archived generations' queues (#2874): a stopped recipient's
        // filings still owe their senders notices.
        let mut queues = agent_queues(&self.registry);
        queues.extend(archived_agent_queues(&self.registry));
        let mut found = Vec::new();
        for (agent, queue) in queues {
            let failed = queue.join(agent_queue::queue::FAILED);
            let entries = match fs::read_dir(&failed) {
                Ok(entries) => entries,
                // No failed/ yet: nothing filed there.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                // Unreadable: this pass cannot tell what is filed, so it prunes nothing.
                Err(_) => return None,
            };
            for entry in entries.flatten() {
                let sidecar = entry.path();
                let Some(name) = sidecar.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let Some(artifact) = name.strip_suffix(".error") else {
                    continue;
                };
                let Ok(Value::Object(meta)) = crate::agent::read_private_json(&sidecar) else {
                    continue;
                };
                // Every filing: a possibly-submitted one is never retried either, and its
                // sender is told too (#2874); the report decides who hears of which.
                let error = meta
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let path = failed.join(artifact);
                let document = match crate::agent::read_private_json(&path) {
                    Ok(Value::Object(document)) => document,
                    _ => serde_json::Map::new(),
                };
                let text = agent_queue::text::original(&document).unwrap_or_default();
                let id = record_id(&path, &document);
                found.push(UndeliveredFiling {
                    agent: agent.clone(),
                    owner: crate::agent::owner_prompt(&id, &document),
                    id,
                    failed_at: meta.get("failed_at").and_then(Value::as_f64).unwrap_or(0.0),
                    excerpt: message_excerpt(text),
                    error: error.chars().take(400).collect(),
                    sender: crate::failed_digest::sender_of(&document, text),
                    reached_pane: recorded_reach(&document),
                    path,
                });
            }
        }
        found.sort_by(|left, right| left.failed_at.total_cmp(&right.failed_at));
        Some(found)
    }

    fn quarantined_misroutes(&mut self, since: f64) -> Vec<QuarantinedPrompt> {
        let cutoff = UNIX_EPOCH + Duration::from_secs_f64(since.max(0.0));
        let mut found = Vec::new();
        // Archived queues too (#2874): a stopped recipient's misroute filing still owes
        // its coordinator notice.
        let mut queues = agent_queues(&self.registry);
        queues.extend(archived_agent_queues(&self.registry));
        for (agent, queue) in queues {
            for (path, modified) in queue_records(&queue.join("failed")) {
                if modified < cutoff {
                    continue;
                }
                let Ok(Value::Object(document)) = crate::agent::read_private_json(&path) else {
                    continue;
                };
                if document.get("probable_misroute") != Some(&Value::Bool(true)) {
                    continue;
                }
                let Some(failed_at) = document.get("delivery_failed_at").and_then(Value::as_f64)
                else {
                    continue;
                };
                if failed_at < since {
                    continue;
                }
                let id = record_id(&path, &document);
                found.push(QuarantinedPrompt {
                    agent: agent.clone(),
                    owner: crate::agent::owner_prompt(&id, &document),
                    id,
                    failed_at,
                    excerpt: message_excerpt(
                        document.get("text").and_then(Value::as_str).unwrap_or(""),
                    ),
                    error: document
                        .get("delivery_error")
                        .and_then(Value::as_str)
                        .unwrap_or("no error was recorded")
                        .to_owned(),
                    reached_pane: recorded_reach(&document),
                    path,
                });
            }
        }
        found.sort_by(|left, right| left.failed_at.total_cmp(&right.failed_at));
        found
    }

    fn sender_states(&mut self) -> Option<Vec<SenderState>> {
        let manager = ManagedAgents::new(self.client, &self.registry).ok()?;
        let names = agent_queue::registry::names(&self.registry).ok()?;
        let mut found = Vec::new();
        for agent in names {
            let Ok(directory) = agent_queue::registry::directory(&self.registry, &agent) else {
                continue;
            };
            // Headless queues are their wrappers' journal; the pending bound and these notices
            // are for interactive queues.
            let headless = crate::agent::read_private_json(&directory.join("agent.json"))
                .ok()
                .is_some_and(|record| record["mode"] == "headless");
            if headless {
                continue;
            }
            let queue = directory.join("queue");
            let directories = agent_queue::queue::QueueDirectories::new(&queue);
            let hold = manager.generation_hold(&agent);
            let mut read = |path: &Path,
                            kind: &dyn Fn(
                &serde_json::Map<String, Value>,
            ) -> Option<SenderStateKind>| {
                let Ok(Value::Object(document)) = crate::agent::read_private_json(path) else {
                    return;
                };
                let Some(kind) = kind(&document) else {
                    return;
                };
                let text = agent_queue::text::original(&document).unwrap_or_default();
                found.push(SenderState {
                    agent: agent.clone(),
                    id: record_id(path, &document),
                    path: path.to_path_buf(),
                    sender: crate::failed_digest::sender_of(&document, text),
                    excerpt: message_excerpt(text),
                    queued_at: document
                        .get("queued_at")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    kind,
                });
            };
            for lane in [&directories.inbox, &directories.inbox_v2] {
                for (path, _) in queue_records(lane) {
                    read(&path, &|document| {
                        Some(match &hold {
                            Some(reason) => SenderStateKind::Held(reason.clone()),
                            None => SenderStateKind::Pending(
                                document
                                    .get("delivery_error")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            ),
                        })
                    });
                }
            }
            for (path, _) in queue_records(&directories.cancelled) {
                read(&path, &|document| {
                    let detail = document.get("cancel_detail").and_then(Value::as_str)?;
                    match document.get("cancel_reason").and_then(Value::as_str) {
                        Some("expired") if detail.starts_with("pending_expiry:") => {
                            Some(SenderStateKind::Expired(
                                document
                                    .get("cancelled_at")
                                    .and_then(Value::as_f64)
                                    .unwrap_or(0.0),
                                detail.to_owned(),
                            ))
                        }
                        Some("stranded-archived" | "stranded-expired") => {
                            Some(SenderStateKind::Stranded {
                                ever_typed: ever_typed_record(document),
                            })
                        }
                        _ => None,
                    }
                });
            }
            // A filing reclassified delivered on later transcript proof (#2875): its
            // sender is told it arrived.
            for (path, _) in queue_records(&directories.processed) {
                read(&path, &|document| {
                    document
                        .contains_key("reclassified_at")
                        .then_some(SenderStateKind::ReclassifiedDelivered)
                });
            }
        }
        // Archived generations (#2874): prompts their archive sweep set aside, prompts
        // still pending there, and reclassified deliveries still owe their senders the
        // word — no live drain will ever report them.
        for (agent, queue) in archived_agent_queues(&self.registry) {
            let directories = agent_queue::queue::QueueDirectories::new(&queue);
            let mut read = |path: &Path,
                            kind: &dyn Fn(
                &serde_json::Map<String, Value>,
            ) -> Option<SenderStateKind>| {
                let Ok(Value::Object(document)) = crate::agent::read_private_json(path) else {
                    return;
                };
                let Some(kind) = kind(&document) else {
                    return;
                };
                let text = agent_queue::text::original(&document).unwrap_or_default();
                found.push(SenderState {
                    agent: agent.clone(),
                    id: record_id(path, &document),
                    path: path.to_path_buf(),
                    sender: crate::failed_digest::sender_of(&document, text),
                    excerpt: message_excerpt(text),
                    queued_at: document
                        .get("queued_at")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    kind,
                });
            };
            for lane in [&directories.inbox, &directories.inbox_v2] {
                for (path, _) in queue_records(lane) {
                    read(&path, &|document| {
                        Some(SenderStateKind::Stranded {
                            ever_typed: ever_typed_record(document),
                        })
                    });
                }
            }
            for (path, _) in queue_records(&directories.cancelled) {
                read(
                    &path,
                    &|document| match document.get("cancel_reason").and_then(Value::as_str) {
                        Some("stranded-archived" | "stranded-expired") => {
                            Some(SenderStateKind::Stranded {
                                ever_typed: ever_typed_record(document),
                            })
                        }
                        Some("expired")
                            if document
                                .get("cancel_detail")
                                .and_then(Value::as_str)
                                .is_some_and(|detail| detail.starts_with("pending_expiry:")) =>
                        {
                            Some(SenderStateKind::Expired(
                                document
                                    .get("cancelled_at")
                                    .and_then(Value::as_f64)
                                    .unwrap_or(0.0),
                                document
                                    .get("cancel_detail")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            ))
                        }
                        _ => None,
                    },
                );
            }
            for (path, _) in queue_records(&directories.processed) {
                read(&path, &|document| {
                    document
                        .contains_key("reclassified_at")
                        .then_some(SenderStateKind::ReclassifiedDelivered)
                });
            }
        }
        Some(found)
    }

    fn team_declaration_flags(&mut self) -> Vec<Value> {
        crate::subagents::team_declaration_flags(&self.registry, &self.teams_state)
    }

    fn terminal_server_unjudged(&mut self) -> bool {
        self.terminal_unjudged_latest
    }

    fn control_facts(&mut self) -> Option<ControlFacts> {
        self.control_latest.clone()
    }

    fn rebuild_control_facts(&mut self) -> Option<Result<ControlFacts>> {
        // The drain client, outside the observer's spent budget: the
        // rebuilt view is filesystem truth, and a deadline observation
        // used up mustn't cancel it.
        let built = ManagedAgents::new(self.drain_client, &self.registry)
            .and_then(|manager| self.build_control_facts(&manager));
        if let Ok(facts) = &built {
            // Always, not only when somebody is designated: a
            // designation that stopped resolving empties the role.
            self.set_designated(facts.designated.clone());
            self.control_latest = Some(facts.clone());
        }
        Some(built)
    }

    fn reobserve(&mut self, agent: &str) -> Option<Result<Observation>> {
        // The drain client, for the rebuilt view's reason and one
        // more: the observer answers from the snapshot and the
        // budget this pass began with, which is exactly the stale
        // read the re-observation exists to replace, and it keeps
        // idle screens from earlier passes besides. Nothing here
        // holds a lock, and the screen is read whole rather than
        // through the kept-screen path, so a verdict the pane no
        // longer shows can't come back from a cache.
        Some((|| {
            let manager = ManagedAgents::new(self.drain_client, &self.registry)?;
            let row = manager.watch_status(agent, &mut crate::subagents::FleetCache::new());
            if row["record_error"] == true {
                return Err(fail(format!(
                    "the record couldn't be read again: {}",
                    row["probe_error"].as_str().unwrap_or("unknown error")
                )));
            }
            if !row_checkable(&row) {
                return Err(fail(
                    "the lane is moving, taken over, or no longer running, so its status can't be judged again",
                ));
            }
            let headless = row["adapter"].as_str() == Some(crate::headless::ADAPTER);
            let gone = (row["agent_status"] == "unknown"
                || (headless
                    && matches!(row["agent_status"].as_str(), Some("dead" | "unreachable"))))
                && !row["probe_error"].is_null();
            let screen = if gone || headless {
                None
            } else {
                Some(manager.watch_read(agent, SCREEN_LINES)?)
            };
            Ok(self.observation(
                row,
                agent.to_owned(),
                gone,
                screen,
                &crate::work_state::PassProc::default(),
            ))
        })())
    }

    fn stamp_finished(
        &mut self,
        agent: &str,
        stamp: &StampRequest,
        queued_inputs: usize,
        expected_token: Option<&str>,
        now: f64,
    ) -> Option<Result<StampOutcome>> {
        Some(
            ManagedAgents::new(self.drain_client, &self.registry)
                .and_then(|manager| {
                    manager.stamp_finished_and_rehome(
                        agent,
                        &stamp.0,
                        queued_inputs,
                        expected_token,
                        now,
                    )
                })
                .map(StampOutcome),
        )
    }

    fn clear_finished(
        &mut self,
        agent: &str,
        expected_token: Option<&str>,
    ) -> Option<Result<bool>> {
        Some(
            ManagedAgents::new(self.drain_client, &self.registry)
                .and_then(|manager| manager.clear_finished_stamp(agent, expected_token)),
        )
    }

    fn designated_coordinator(&mut self) -> Option<String> {
        // Always fresh, never the cache: a designation kept across
        // passes is exactly the stale root a proved probe beside
        // this one would contradict. A failed read answers nobody
        // (and drops the cache in `read_designation`), so status
        // pages and team notices sink to the configured name rather
        // than skipping or mailing a lane on old evidence.
        let manager = ManagedAgents::new(self.client, &self.registry).ok()?;
        self.read_designation(&manager).ok()?;
        self.designated_latest.clone()
    }

    fn has_bridge_alert_source(&self) -> bool {
        true
    }

    fn bridge_alert_settings(&mut self) -> Option<BridgeAlertSettings> {
        Some(bridge_alerts::managed_settings(self))
    }

    fn bridge_alert_facts(&mut self, request: &BridgeAlertRequest<'_>) -> Option<BridgeAlertFacts> {
        Some(bridge_alerts::managed_facts(self, request))
    }

    fn coordinator_screen(&mut self) -> Option<(String, Option<String>, String)> {
        self.coordinator_latest.clone()
    }

    fn coordinator_observation(&mut self) -> Option<Observation> {
        self.coordinator_observation_latest.clone()
    }
    fn cloud_health(&mut self, deadline: Instant) -> Vec<Value> {
        let client = self.client;
        let registry = self.registry.clone();
        let designated = self.designated_latest.clone();
        run_cloud_tails(
            &mut self.cloud_health_latest,
            &mut self.cloud_cursor,
            designated.as_deref(),
            deadline,
            |name, row| {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let manager = ManagedAgents::new(client, &registry)
                    .ok()?
                    .with_cloud_list_timeout(remaining.min(Duration::from_secs(15)));
                Some(manager.cloud_health_turn(
                    name,
                    row["token"].as_str(),
                    row["session_id"].as_str(),
                ))
            },
        );
        self.cloud_health_latest.clone()
    }

    fn status_requests(
        &mut self,
        skip: &BTreeSet<String>,
        now: f64,
    ) -> std::result::Result<Option<StatusRequests>, String> {
        let Some(config) = status_requests::StatusConfig::load(&self.registry)? else {
            self.status_watch = None;
            return Ok(None);
        };
        // Watch the directory the configuration names now, before the
        // scan, so a change during it is queued rather than missed; one
        // created since, a changed configuration, or a directory
        // replaced at the same path is picked up here.
        let directory = config.directory(&self.registry);
        status_requests::DirectoryWatch::refresh(&mut self.status_watch, &directory);
        let now = UNIX_EPOCH + Duration::from_secs_f64(now.max(0.0));
        let scan = status_requests::scan(&self.registry, &config, skip, now)?;
        Ok(Some(StatusRequests {
            config,
            open: scan.open,
            problems: scan.problems,
        }))
    }

    fn wait_for_status_change(&mut self, clock: &dyn Clock, duration: Duration) -> bool {
        match &self.status_watch {
            Some(watch) => watch.wait(duration, &|| clock.terminated()),
            None => {
                clock.sleep(duration);
                false
            }
        }
    }

    fn editor_screens(&mut self) -> Vec<(String, String, String)> {
        let Ok(manager) = ManagedAgents::new(self.client, &self.registry) else {
            return Vec::new();
        };
        let screened = std::mem::take(&mut self.screened);
        let screens: Vec<(String, String, String)> = screened
            .iter()
            .filter_map(|name| {
                let harness = manager.harness_name(name).ok()?;
                let (_, screen) = manager.watch_visible(name, SCREEN_LINES).ok()?;
                Some((name.clone(), screen, harness))
            })
            .collect();
        self.screened = screened;
        screens
    }

    fn agent_queue(&self, agent: &str) -> Option<PathBuf> {
        agent_queues(&self.registry)
            .into_iter()
            .find_map(|(name, queue)| (name == agent).then_some(queue))
    }

    fn agent_pane(&self, agent: &str) -> Option<String> {
        ManagedAgents::new(self.client, &self.registry)
            .ok()?
            .pane_info(agent)
            .ok()
            .map(|info| info.pane_id)
    }

    fn agent_harness(&self, agent: &str) -> Option<String> {
        ManagedAgents::new(self.client, &self.registry)
            .ok()?
            .harness_name(agent)
            .ok()
    }

    fn permission_policy(&self, agent: &str) -> crate::profiles::PermissionPolicy {
        // A record or profile file that cannot be read means the policy is
        // unknown: report only (no key is sent, the prompt is paged as
        // before), never the built-in refusal, which could override an
        // agent's `permission_prompts: "report"`.
        let policy = ManagedAgents::new(self.client, &self.registry)
            .map_err(|error| error.to_string())
            .and_then(|manager| {
                manager
                    .permission_policy_for(agent)
                    .map_err(|error| error.to_string())
            });
        policy_or_report(agent, policy)
    }

    fn team_undeliverable_notices(&mut self) -> Vec<(PathBuf, Value)> {
        crate::subagents::team_undeliverable_notices(&self.registry, &self.teams_state)
    }

    fn stranded_notice_files(&mut self) -> Vec<PathBuf> {
        let dir = self.registry.join(".stranded-notices");
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        files.sort();
        files
    }

    /// Outbox entries `agent-teams pump --deferred` retries: `deferred`, and `undeliverable` as
    /// the first #721 build stored it.
    fn team_outbox_waiting(&mut self) -> usize {
        let outbox = self.teams_state.join("outbox");
        let Ok(entries) = fs::read_dir(outbox) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
            .filter_map(|entry| fs::read_to_string(entry.path()).ok())
            .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(|entry| matches!(entry["state"].as_str(), Some("deferred" | "undeliverable")))
            .count()
    }

    fn drain_queues(
        &mut self,
        stale: Duration,
        check_only: bool,
        now_millis: u64,
        pacing_state_dir: Option<Arc<Path>>,
    ) -> Vec<Value> {
        // Never the observer (#2834 agentctl-delivery-lag): on a large
        // registry observation spent the whole pass budget first, and the
        // snapshotting client's deadline then cancelled every drain call,
        // so queued prompts waited for another watcher's serial walk. The
        // drain client carries no deadline; each agent keeps its own drain
        // deadlines inside `drain_pending`.
        let Ok(manager) = ManagedAgents::new(self.drain_client, &self.registry) else {
            return Vec::new();
        };
        let rows = manager.drain_pending(stale, check_only, now_millis, pacing_state_dir);
        if !check_only {
            // A real drain went around the observer, so its kept answers
            // may predate the typing and its deadline may be spent: later
            // reads in the pass ask Herdr afresh, each under the call cap
            // alone. A check-only drain typed nothing, so it keeps both.
            self.client.begin_pass(None);
        }
        rows
    }

    /// Only an agent with a waiter record can have waiters, so the record directories name
    /// every candidate, the coordinator included.
    fn delivery_waits(&mut self) -> Vec<(String, Value)> {
        let Ok(entries) = fs::read_dir(self.registry.join(".waiting")) else {
            return Vec::new();
        };
        let mut agents: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
            .collect();
        agents.sort();
        agents
            .into_iter()
            .filter_map(|agent| {
                let report = crate::lock_wait::contention(&self.registry, &agent);
                let waiting = report["waiters"]
                    .as_array()
                    .is_some_and(|list| !list.is_empty());
                waiting.then_some((agent, report))
            })
            .collect()
    }

    fn visible_screens(&mut self) -> Vec<(String, String)> {
        // A fresh view: a snapshotting client would otherwise answer from the last pass.
        self.client
            .begin_pass(Some(Instant::now() + PASS_CALL_TIMEOUT));
        let Ok(manager) = ManagedAgents::new(self.client, &self.registry) else {
            return Vec::new();
        };
        let manager = manager.with_project_workspace_resolved();
        // A handover between passes moves the blocked-prompt check
        // with it, rather than leaving the quick check reading the
        // former coordinator's rows as the coordinator's. A failed
        // read checks nobody: the quick check can't tell whose
        // prompt the coordinator's own check owns.
        if self.read_designation(&manager).is_err() {
            return Vec::new();
        }
        let coordinator = self.designated_latest.clone();
        let client = self.client;
        let mut screens: Vec<(String, String)> =
            bounded_map(&self.screened, PASS_WORKERS, |name| {
                // A view scrolled back shows old rows, perhaps an old prompt: it is no evidence.
                manager
                    .watch_visible(name, SCREEN_LINES)
                    .ok()
                    .filter(|(pane, _)| client.pane_at_bottom(pane))
                    .map(|(_, text)| (name.clone(), text))
            })
            .into_iter()
            .flatten()
            .collect();
        // The coordinator is never among the screened (it has no
        // observation), but the quick check reads its visible rows
        // too (#1158). With nobody designated there's no such screen:
        // a lane reusing the dead coordinator's name was screened as
        // an ordinary lane above, or not at all.
        if let Some(coordinator) =
            coordinator.filter(|coordinator| !screens.iter().any(|(name, _)| name == coordinator))
        {
            if let Some((_, text)) = manager
                .watch_visible(&coordinator, SCREEN_LINES)
                .ok()
                .filter(|(pane, _)| client.pane_at_bottom(pane))
            {
                self.coordinator_latest = Some((
                    coordinator.clone(),
                    self.agent_harness(&coordinator),
                    text.clone(),
                ));
                screens.push((coordinator, text));
            }
        }
        // Start the next check further along, so a slow server that cuts every check short at
        // its deadline does not leave the same agents unread each time.
        let turn = PASS_WORKERS.min(self.screened.len());
        self.screened.rotate_left(turn);
        screens
    }

    fn observe(&mut self) -> Result<Vec<Observation>> {
        self.bridge_roster = Vec::new();
        let started = Instant::now();
        let deadline = check_deadline(started, self.budget);
        self.client.begin_pass(deadline);
        let cloud_timeout = deadline.map_or(PASS_CLOUD_TIMEOUT, |deadline| {
            PASS_CLOUD_TIMEOUT.min(deadline.saturating_duration_since(started))
        });
        let manager = ManagedAgents::new(self.client, &self.registry)?
            .with_project_workspace_resolved()
            .with_cloud_list_timeout(cloud_timeout);
        let mut rows = manager.watch_rows()?;
        self.coordinator_observation_latest = None;
        // The designation first, before any check decides who to
        // watch. One nobody can resolve leaves the role empty for
        // the checks and the configured name stays the sink, while
        // one nobody could read ends the observation here: the pass
        // reports the error and moves no episode, health row, stamp
        // or span on a root it couldn't prove.
        self.read_designation(&manager)?;
        self.terminal_unjudged_latest = false;
        let coordinator = self.designated_latest.clone();
        // Only a running or starting record is checked live, a paused
        // local lane included so its finish can be stamped; a paused
        // cloud lane has no episode to stamp from, so its row is
        // already all the watcher reads.
        let live: Vec<usize> = (0..rows.len())
            .filter(|&index| {
                let row = &rows[index];
                row["record_error"] != true
                    && (row["paused"] != true || row["adapter"].as_str() != Some("agentcloud"))
                    && matches!(row["lifecycle"].as_str(), Some("running" | "starting"))
            })
            .collect();
        let (cloud, local): (Vec<usize>, Vec<usize>) = live
            .into_iter()
            .partition(|&index| rows[index]["adapter"].as_str() == Some("agentcloud"));
        self.progress(&format!(
            "{} records, {} to check through Herdr, {} agentcloud",
            rows.len(),
            local.len(),
            cloud.len()
        ));
        let proc_view = crate::work_state::PassProc::default();
        let total = local.len();
        let done = std::sync::atomic::AtomicUsize::new(0);
        let (checks, cloud_rows) = {
            let this = &*self;
            let manager = &manager;
            let rows = &rows;
            std::thread::scope(|scope| {
                // agentcloud sessions share one fleet listing, fetched only when a running
                // cloud record needs it, beside the Herdr checks.
                let cloud_thread = scope.spawn(|| {
                    let mut fleet = crate::subagents::FleetCache::new();
                    cloud
                        .iter()
                        .map(|&index| {
                            let name = rows[index]["name"].as_str().unwrap_or_default();
                            (index, manager.watch_status(name, &mut fleet))
                        })
                        .collect::<Vec<_>>()
                });
                let checks = bounded_map(&local, PASS_WORKERS, |&index| {
                    let begun = Instant::now();
                    let checked = this.check(manager, &rows[index], &proc_view, deadline);
                    let count = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    let name = rows[index]["name"].as_str().unwrap_or("?");
                    match &checked {
                        Some(checked) => this.progress(&format!(
                            "[{count}/{total}] {name}: {} in {:.1} s{}",
                            checked.row["agent_status"]
                                .as_str()
                                .unwrap_or("not watched"),
                            begun.elapsed().as_secs_f64(),
                            if checked.reused {
                                ", screen unchanged"
                            } else {
                                ""
                            },
                        )),
                        None => this.progress(&format!(
                            "[{count}/{total}] {name}: not checked, the pass budget ran out"
                        )),
                    }
                    (index, checked)
                });
                (checks, cloud_thread.join().unwrap_or_default())
            })
        };
        for (index, row) in cloud_rows {
            rows[index] = row;
        }
        self.cloud_health_latest = rows
            .iter()
            .filter(|r| r["adapter"] == "agentcloud")
            .map(cloud_health_row)
            .collect();
        let mut observations = Vec::new();
        let mut unchecked = Vec::new();
        let mut screens = BTreeMap::new();
        let mut reused = 0;
        for (index, checked) in checks {
            match checked {
                Some(checked) => {
                    reused += usize::from(checked.reused);
                    // The coordinator's screen was read this pass: it is the
                    // freshest word on its blockage, replacing any stale read.
                    // Its kept screen is kept too, so an unchanged idle
                    // coordinator costs no recent read next pass.
                    if let Some(coordinator) = coordinator
                        .as_ref()
                        .filter(|name| rows[index]["name"].as_str() == Some(name.as_str()))
                    {
                        if let Some(kept) = checked.kept.clone() {
                            screens.insert(coordinator.clone(), kept);
                        }
                        self.coordinator_latest = checked
                            .coordinator_screen
                            .map(|(harness, screen)| (coordinator.clone(), harness, screen));
                        self.coordinator_observation_latest = checked.coordinator_observation;
                    }
                    if let Some(observation) = checked.observation {
                        if let Some(kept) = checked.kept {
                            screens.insert(observation.name.clone(), kept);
                        }
                        observations.push(observation);
                    }
                    rows[index] = checked.row;
                }
                None => unchecked.push(index),
            }
        }
        self.screens = screens;
        // The quick check reports blocked agents, which a paused
        // lane isn't judged for, so finish-only screens stay out.
        self.screened = observations
            .iter()
            .filter(|observation| {
                !observation.finish_only
                    && observation.screen.is_some()
                    && observation.headless.is_none()
            })
            .map(|observation| observation.name.clone())
            .collect();
        // A record this build cannot read is watched as unreachable rather than silently
        // dropped: the coordinator should hear about it.
        for row in &rows {
            // A record that became unreadable while its check ran was observed by that check.
            if row["record_error"] == true
                && row["name"].as_str() != coordinator.as_deref()
                && !observations
                    .iter()
                    .any(|seen| row["name"] == seen.name.as_str())
            {
                let name = row["name"].as_str().unwrap_or_default().to_owned();
                observations.push(self.observation(row.clone(), name, true, None, &proc_view));
            }
        }
        self.progress(&format!(
            "checked {} agents in {:.1} s ({} watched, {} of their screens unchanged since the last pass, {} not checked)",
            total - unchecked.len(),
            started.elapsed().as_secs_f64(),
            observations.len(),
            reused,
            unchecked.len()
        ));
        // The bridge roster (#3059) from the rows this pass already
        // built, cloud listing included, before the all-gone error
        // can end the pass. No second listing is ever made.
        self.bridge_roster = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                Some(BridgeRosterFact {
                    name: row["name"].as_str()?.to_owned(),
                    adapter: row["adapter"].as_str().map(str::to_owned),
                    lifecycle: row["lifecycle"].as_str().map(str::to_owned),
                    paused: row["paused"] == true,
                    move_pending: row["move_pending"] == true,
                    status: row["agent_status"].as_str().map(str::to_owned),
                    probe_error: !row["probe_error"].is_null(),
                    record_error: row["record_error"] == true,
                    unchecked: unchecked.contains(&index),
                })
            })
            .collect();
        // When every watched agent is unreachable at once the
        // terminal server, not every harness, is gone; `agentctl
        // watch` reports and repairs that. The budget's cuts are
        // judged in `terminal_server_judgement`: a paused one
        // doesn't suppress the error, and an unpaused one leaves
        // the pass unjudged, which stamps no death below.
        let judgement = terminal_server_judgement(&rows, &observations, &unchecked);
        self.terminal_unjudged_latest = judgement == TerminalServer::Unjudged;
        if judgement == TerminalServer::Down {
            return Err(fail(
                "no watched agent could be probed; the terminal server may be down",
            ));
        }
        // Notices go where the role-effective tree puts them, with
        // the designation this pass read rather than the one the
        // watcher started under. The configured coordinator overrides
        // the sink alone, and the pass rebuilds this view after its
        // finished stamps before it decides a single recipient.
        self.pass_rows = rows.clone();
        let facts = self.build_control_facts(&manager)?;
        for observation in &mut observations {
            observation.recipient = facts.node(&observation.name).and_then(|node| {
                finished::sink_recipient(
                    node.recipient.as_deref(),
                    facts.designated.as_deref(),
                    &self.coordinator,
                )
            });
        }
        self.control_latest = Some(facts);
        // A coordinator the live checks never reached still gets a
        // sweep row (#3100): stopped, paused, cloud, or absent from
        // the roster. One the budget cut short stays unproven by
        // absence of a row, and with nobody designated there's no
        // row at all, so a lane reusing the dead coordinator's name
        // can't reach the sweep as a turnover candidate.
        if let Some(coordinator) = coordinator.as_ref().filter(|coordinator| {
            self.coordinator_observation_latest.is_none()
                && !unchecked
                    .iter()
                    .any(|&index| rows[index]["name"].as_str() == Some(coordinator.as_str()))
        }) {
            let row = rows
                .iter()
                .find(|row| row["name"].as_str() == Some(coordinator.as_str()));
            let status = row.map_or_else(
                || "gone".to_owned(),
                |row| coordinator_health_status(row, false),
            );
            self.coordinator_observation_latest = Some(Observation {
                name: coordinator.clone(),
                status,
                screen: None,
                has_delivered: false,
                has_pending: false,
                detail: row.map_or_else(
                    || "coordinator absent from the roster".to_owned(),
                    |row| row["probe_error"].as_str().unwrap_or_default().to_owned(),
                ),
                recipient: None,
                backlog: crate::turn_state::Backlog::default(),
                work: None,
                progress: None,
                harness: row.and_then(|row| row["harness"].as_str().map(str::to_owned)),
                transcript: None,
                headless: None,
                standing: false,
                pinned: false,
                record_token: row.and_then(|row| row["token"].as_str().map(str::to_owned)),
                finish_only: false,
                proved_gone: row.is_some_and(proved_gone),
            });
        }
        // An agent the pass had no time for is named, so the report says the pass was partial.
        for index in unchecked {
            let name = rows[index]["name"].as_str().unwrap_or_default().to_owned();
            if Some(&name) == coordinator.as_ref() {
                continue;
            }
            observations.push(Observation {
                name,
                status: UNCHECKED.to_owned(),
                screen: None,
                has_delivered: false,
                has_pending: false,
                detail: format!(
                    "not checked: the pass's {} s budget ran out",
                    self.budget.map_or(0, |budget| budget.as_secs())
                ),
                recipient: None,
                backlog: crate::turn_state::Backlog::default(),
                work: None,
                progress: None,
                harness: None,
                transcript: None,
                headless: None,
                standing: false,
                pinned: false,
                record_token: rows[index]["token"].as_str().map(str::to_owned),
                finish_only: rows[index]["paused"] == true,
                proved_gone: false,
            });
        }
        Ok(observations)
    }
}

/// The production notifier: the same durable queue as `agentctl send`. A coordinator
/// that is busy keeps the notice queued; only the coordinator is ever typed into.
pub struct ManagedNotifier<'a, A: ManagedApi + ?Sized> {
    client: &'a A,
    registry: PathBuf,
    /// The agent-teams state directory `agent-teams pump` runs against.
    teams_state: PathBuf,
    /// The chat bridge state directory whose outbound helper posts owner alarms.
    owner_alarm_bridge: Option<PathBuf>,
}

impl<'a, A: ManagedApi + ?Sized> ManagedNotifier<'a, A> {
    /// Queue notices for coordinators registered in `registry`.
    pub fn new(client: &'a A, registry: &Path) -> Self {
        Self {
            client,
            registry: registry.to_owned(),
            teams_state: crate::subagents::agent_teams_state_dir(),
            owner_alarm_bridge: None,
        }
    }

    /// Post owner alarms through the outbound helper of the chat bridge whose state directory
    /// is `bridge` (#844 watch-notice-route); `None` leaves them logged only.
    #[must_use]
    pub fn with_owner_alarm_bridge(mut self, bridge: Option<PathBuf>) -> Self {
        self.owner_alarm_bridge = bridge;
        self
    }
}

/// The longest a watcher-started `agent-teams pump` may run before it is killed (#721).
const TEAM_PUMP_DEADLINE: Duration = Duration::from_secs(300);

/// Attempts a batch is re-queued under a fresh ID after landing in the queue's
/// failed set. A failed entry may have been typed, so agentctl never replays it
/// under its own ID; a watcher notice is safe to repeat, but not forever.
const NOTICE_REQUEUE_ATTEMPTS: u32 = 3;

/// The queue ID for attempt `attempt` of one batch: the batch ID itself, then
/// deterministic re-queue suffixes, so a restart walks the same chain.
fn attempt_message_id(message_id: &str, attempt: u32) -> String {
    if attempt == 0 {
        message_id.to_owned()
    } else {
        format!("{message_id}-r{attempt}")
    }
}

impl<A: ManagedApi + ?Sized> Notifier for ManagedNotifier<'_, A> {
    fn follow_observed_session(&mut self, agent: &str) -> Result<bool> {
        ManagedAgents::new(self.client, &self.registry)?.follow_observed_session(agent)
    }
    fn recover_transient(
        &mut self,
        agent: &str,
        cause: crate::stuck::StuckCause,
    ) -> Result<String> {
        ManagedAgents::new(self.client, &self.registry)?.recover_transient(agent, cause)
    }
    fn turnover_coordinator(
        &mut self,
        agent: &str,
        profile_name: &str,
        row: &Value,
    ) -> Result<Value> {
        let manager = ManagedAgents::new(self.client, &self.registry)?;
        let status = manager.status(agent).unwrap_or_else(|_| json!({}));
        let cwd = status["cwd"]
            .as_str()
            .map(PathBuf::from)
            .or_else(|| self.registry.parent().map(Path::to_path_buf))
            .ok_or_else(|| fail("turnover has no cwd"))?;
        // The dead lane's own root when a record stands (#3328 review):
        // its cwd may be a slot it wrote, and a profile file there must
        // never choose the replacement coordinator's launch. A lane
        // with no readable record keeps the search from its cwd.
        let root = match manager.configuration_root_for_agent(agent, false)? {
            Some(root) => root,
            None => crate::profiles::configuration_root(&cwd, &self.registry, false)?,
        };
        let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
        let profile = profiles
            .get(profile_name)
            .ok_or_else(|| fail(format!("unknown turnover profile {profile_name:?}")))?;
        let model = if profile.harness == "muse" {
            Some(crate::profiles::working_muse_model(
                profile.model.as_deref(),
            )?)
        } else {
            profile.model.clone()
        };
        let brief = format!(
            "Emergency coordinator turnover. The previous coordinator was rechecked dead: {row}.              Read agentctl list/tree, queues and transcript tails read-only first, replay missed              prompts verbatim from queues and transcripts, then coordinate. Report what was not recovered.");
        // The replacement starts into the old coordinator's slot below,
        // so the stop must leave it standing (#3328): a plain stop would
        // refuse on the dead lane's blockers, or worse, remove a clean
        // slot the replacement needs. Interactive lanes had this problem
        // already; a slotted headless coordinator widens it.
        let stopped = if status.as_object().is_some_and(|o| !o.is_empty()) {
            Some(manager.stop_with_options(
                agent,
                crate::subagents::StopOptions {
                    keep_slot: status["slot"].as_str().is_some_and(|slot| !slot.is_empty()),
                    ..crate::subagents::StopOptions::default()
                },
            )?)
        } else {
            None
        };
        let options = crate::subagents::StartOptions {
            workspace_id: None,
            reuse_pane: None,
            profile: Some(profile_name.to_owned()),
            harness: profile.harness.clone(),
            model: model.clone(),
            resume: None,
            harness_args: profile.argv.clone(),
            environment: profile.environment.clone(),
            brief: Some(brief),
            purpose: None,
            startup_timeout: Duration::from_secs(120),
            delivery: crate::agent::DrainOptions::of_kind(SendKind::Brief),
            cloud: profile.cloud.clone(),
            slot: status["slot"]
                .as_str()
                .map(|slot| crate::subagents::SlotLaunch {
                    slot: slot.to_owned(),
                    isolation: status["slot_isolation"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| profile.slot_isolation.clone()),
                    project: status["slot_project"].as_str().map(PathBuf::from),
                    write_sandbox: profile.write_sandbox,
                    // The replacement works where the old coordinator
                    // did: at its Eden alias, not back at the mount
                    // (#3195).
                    checkout_alias: status["slot_checkout_alias"].as_str().map(PathBuf::from),
                    ..crate::subagents::SlotLaunch::default()
                })
                .or_else(|| {
                    profile.write_sandbox.then(|| {
                        // The same derivation a start makes, directory
                        // included, so the resolver can make the slot
                        // manager agree this is the slot it keeps there.
                        // A coordinator that wasn't standing in a slot
                        // keeps the old fallback: its own name, with no
                        // directory to check, since nothing was derived.
                        let derived = crate::subagents::slot_from_cwd(&cwd);
                        crate::subagents::SlotLaunch {
                            slot: derived
                                .as_ref()
                                .map(|(slot, _)| slot.clone())
                                .unwrap_or_else(|| agent.to_owned()),
                            isolation: profile.slot_isolation.clone(),
                            write_sandbox: true,
                            derived_slot_path: derived.map(|(_, directory)| directory),
                            ..crate::subagents::SlotLaunch::default()
                        }
                    })
                }),
            record_edges: false,
            pinned: profile.pinned,
            masked_paths_override: status["masked_paths_override"].as_array().map(|v| {
                v.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            }),
            no_mcp_servers: profile.no_mcp_servers,
            skip_pretrust: true,
        };
        let started = match profile.reasoning_effort.as_deref() {
            Some(effort) => manager.start_with_reasoning_effort(agent, &cwd, effort, options),
            None => manager.start(agent, &cwd, options),
        }
        .map_err(|e| {
            fail(format!(
                "coordinator stopped but replacement failed to start: {e}; next recheck retries"
            ))
        })?;
        let designated = manager.coordinator_set(agent)?;
        Ok(json!({"agent": agent, "model": model, "stopped": stopped,
                  "started": started, "designated": designated}))
    }

    // The plain forms stay watcher notices, so a caller this pass
    // didn't reach can't inherit work-bearing by silence. Producers
    // name their kind through the `_with_kind` forms below.
    fn notify(&mut self, coordinator: &str, text: &str, message_id: &str) -> Result<String> {
        self.notify_with_kind(SendKind::WatcherNotice, coordinator, text, message_id)
    }

    fn notify_urgent(&mut self, coordinator: &str, text: &str, message_id: &str) -> Result<String> {
        self.notify_urgent_with_kind(SendKind::WatcherNotice, coordinator, text, message_id)
    }

    fn notify_urgent_identified(
        &mut self,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<(String, String)> {
        self.notify_urgent_identified_with_kind(
            SendKind::WatcherNotice,
            coordinator,
            text,
            message_id,
        )
    }

    fn notify_expiring(
        &mut self,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        self.notify_expiring_with_kind(
            SendKind::WatcherNotice,
            coordinator,
            text,
            message_id,
            ttl,
            supersede_key,
        )
    }

    fn notify_urgent_expiring(
        &mut self,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        self.notify_urgent_expiring_with_kind(
            SendKind::WatcherNotice,
            coordinator,
            text,
            message_id,
            ttl,
            supersede_key,
        )
    }

    fn notify_tier0(
        &mut self,
        recipient: &str,
        text: &str,
        message_id: &str,
        owed_since: f64,
        entry_count: usize,
        supersede_key: &str,
    ) -> Result<String> {
        self.notify_tier0_with_kind(
            SendKind::WatcherNotice,
            recipient,
            text,
            message_id,
            owed_since,
            entry_count,
            supersede_key,
        )
    }

    fn notify_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<String> {
        self.queue_notice(
            ManagedAgents::new(self.client, &self.registry)?,
            kind,
            coordinator,
            text,
            message_id,
            None,
            None,
        )
    }

    fn notify_urgent_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<String> {
        self.queue_notice(
            ManagedAgents::new(self.client, &self.registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Watcher),
            kind,
            coordinator,
            text,
            message_id,
            None,
            None,
        )
    }

    fn notify_urgent_identified_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
    ) -> Result<(String, String)> {
        self.queue_notice_identified(
            ManagedAgents::new(self.client, &self.registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Watcher),
            kind,
            coordinator,
            text,
            message_id,
            None,
            None,
        )
    }

    fn notify_expiring_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        self.queue_notice(
            ManagedAgents::new(self.client, &self.registry)?,
            kind,
            coordinator,
            text,
            message_id,
            ttl,
            supersede_key,
        )
    }

    fn notify_urgent_expiring_with_kind(
        &mut self,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        self.queue_notice(
            ManagedAgents::new(self.client, &self.registry)?
                .with_lock_rank(agent_queue::fsio::LockRank::Watcher),
            kind,
            coordinator,
            text,
            message_id,
            ttl,
            supersede_key,
        )
    }

    fn notify_tier0_with_kind(
        &mut self,
        kind: SendKind,
        recipient: &str,
        text: &str,
        message_id: &str,
        owed_since: f64,
        entry_count: usize,
        supersede_key: &str,
    ) -> Result<String> {
        let manager = ManagedAgents::new(self.client, &self.registry)?;
        manager.set_pacing_status(owed_since, entry_count);
        // Queue-only, so no DrainOptions carries the kind here. The
        // kind form of `queue_identified` is the seam the control
        // layer owns; tier-0 without it would stamp ordinary.
        let result = manager.queue_identified_kind(
            recipient,
            text,
            None,
            Some(supersede_key),
            Some(message_id),
            kind,
        )?;
        Ok(result.outcome.as_str().to_owned())
    }
    fn last_inbound(&mut self, recipient: &str) -> Option<f64> {
        let queue = agent_queue::registry::directory(&self.registry, recipient)
            .ok()?
            .join("queue");
        std::fs::read_dir(queue.join("processed"))
            .ok()?
            .flatten()
            .filter_map(|entry| agent_queue::queue::load_message(&entry.path()).ok())
            .filter_map(|doc| doc.get("confirmed_at").and_then(Value::as_f64))
            .fold(None, |best: Option<f64>, at| {
                Some(best.map_or(at, |b| b.max(at)))
            })
    }
    fn owner_alarm(&mut self, text: &str, alarm_id: &str) -> Result<String> {
        let Some(bridge) = self.owner_alarm_bridge.as_deref() else {
            return Err(fail(
                "no owner alarm route: start the watcher with --owner-alarm-bridge DIR",
            ));
        };
        let state = crate::chat_runtime::BridgeState::inspect(bridge)
            .map_err(|error| fail(format!("cannot read the chat bridge state: {error}")))?;
        let Some(channel) = state.config().channel_ids.first().cloned() else {
            return Err(fail(
                "the chat bridge has no channel to post the owner alarm to",
            ));
        };
        let request_id = crate::chat_runtime::random_operation_uuid()
            .map_err(|error| fail(error.to_string()))?;
        // #2817: the watcher alarm posts through the bridge in the
        // bridge's voice: tagged, ERROR level, italic. #3060: bridge
        // words of the watcher-alarm family, with no agent name, for
        // the bridge-down and held-queue alarms alike.
        let text =
            crate::chat_runtime::bridge_post_text(crate::chat_runtime::BridgeLevel::Error, text);
        let receipt = crate::chat_service::publish(
            bridge,
            &channel,
            None,
            &request_id,
            &text,
            None,
            &crate::chat_runtime::PostContext::bridge(
                crate::chat_runtime::AuthorOrigin::WatcherAlarm,
            ),
        )
        .map_err(|error| fail(format!("owner alarm {alarm_id} not posted: {error}")))?;
        Ok(format!(
            "posted to {channel} as {}",
            receipt["receipt"]["message_id"].as_str().unwrap_or("?")
        ))
    }

    fn withdraw(&mut self, recipient: &str, message_id: &str) -> Result<String> {
        let result = ManagedAgents::new(self.client, &self.registry)?.cancel_message(
            recipient,
            message_id,
            "replaced by a newer watch-agents notice",
        )?;
        Ok(result["outcome"]
            .as_str()
            .map_or_else(|| result["outcome"].to_string(), str::to_owned))
    }

    fn notice_waiting(&mut self, recipient: &str, message_id: &str) -> Option<bool> {
        let manager = ManagedAgents::new(self.client, &self.registry).ok()?;
        // The digest may have been requeued after a failed copy, under a
        // suffix of its own id; any copy still pending or in flight is
        // the one live copy. An unreadable recipient proves nothing.
        let mut proved = true;
        for attempt in 0..=NOTICE_REQUEUE_ATTEMPTS {
            match manager.message_state(recipient, &attempt_message_id(message_id, attempt)) {
                Ok(Some(QueueMessageState::Pending | QueueMessageState::Inflight)) => {
                    return Some(true);
                }
                Ok(_) => {}
                Err(_) => proved = false,
            }
        }
        proved.then_some(false)
    }

    fn notice_rebatchable(&mut self, recipient: &str, message_id: &str) -> Option<bool> {
        let manager = ManagedAgents::new(self.client, &self.registry).ok()?;
        // Every requeue suffix a retry may have used, as
        // `notice_waiting` reads them. A failed copy is one a retry
        // already requeues past; any other state means the batch
        // reached the queue, and an unreadable recipient proves nothing.
        let mut proved = true;
        for attempt in 0..=NOTICE_REQUEUE_ATTEMPTS {
            match manager.message_state(recipient, &attempt_message_id(message_id, attempt)) {
                Ok(Some(
                    QueueMessageState::Pending
                    | QueueMessageState::Inflight
                    | QueueMessageState::Processed
                    | QueueMessageState::Cancelled,
                )) => return Some(false),
                Ok(_) => {}
                Err(_) => proved = false,
            }
        }
        proved.then_some(true)
    }

    fn flush_draft(&mut self, agent: &str) -> Result<String> {
        ManagedAgents::new(self.client, &self.registry)?.flush_stale_draft(agent)
    }

    fn press_enter(&mut self, agent: &str) -> Result<String> {
        ManagedAgents::new(self.client, &self.registry)?.press_enter(agent)
    }

    fn answer_hooks_trust(&mut self, agent: &str) -> Result<Option<String>> {
        ManagedAgents::new(self.client, &self.registry)?.answer_hooks_trust_if_dialog(agent)
    }
    fn deny_permission_prompt(
        &mut self,
        agent: &str,
        expected: &crate::harness_tui::Denial,
    ) -> Result<Option<String>> {
        let outcome = ManagedAgents::new(self.client, &self.registry)?
            .deny_permission_prompt(agent, Some(expected))?;
        Ok(outcome.map(|report| {
            format!(
                "{agent}: chose {:?} on a {} in pane {}",
                report["option"].as_str().unwrap_or_default(),
                report["kind"].as_str().unwrap_or_default(),
                report["pane_id"].as_str().unwrap_or_default()
            )
        }))
    }

    fn ladder_redraw(&mut self, agent: &str) -> Result<String> {
        ManagedAgents::new(self.client, &self.registry)?.redraw_pane(agent)
    }

    fn ladder_restart(&mut self, agent: &str) -> Result<String> {
        ManagedAgents::new(self.client, &self.registry)?.restart_with_resume(agent)
    }

    fn acknowledge_team_notice(&mut self, path: &Path) -> std::result::Result<(), String> {
        crate::subagents::acknowledge_team_notice(path).map_err(|error| error.to_string())
    }

    /// Start `agent-teams --state-dir DIR pump --deferred` (the binary named by
    /// `$AGENT_TEAMS_BIN`, else `agent-teams` on `PATH`) and return at once: a pump walks
    /// network routes, and the pass must not wait for it. It runs in its own process group,
    /// which a thread kills past [`TEAM_PUMP_DEADLINE`] (route children included) and then
    /// reaps; agent-teams' own lock keeps a second pump from overlapping it. A single pass
    /// (`--once`) exits without waiting, leaving the pump to finish on its own.
    fn run_team_pump(&mut self) -> std::result::Result<String, String> {
        use std::os::unix::process::CommandExt;
        let binary = std::env::var_os("AGENT_TEAMS_BIN")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "agent-teams".into());
        let mut child = std::process::Command::new(&binary)
            .arg("--state-dir")
            .arg(&self.teams_state)
            .args(["pump", "--deferred"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|error| format!("cannot run {}: {error}", binary.to_string_lossy()))?;
        let pid = child.id();
        let group = i32::try_from(pid).unwrap_or(0);
        std::thread::spawn(move || {
            let started = Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => return,
                    Ok(None) if started.elapsed() > TEAM_PUMP_DEADLINE => {
                        if group > 0 {
                            // SAFETY: kill has no memory-safety preconditions; the group is the
                            // one spawned here, and its leader is not yet reaped.
                            unsafe { libc::kill(-group, libc::SIGKILL) };
                        }
                        let _ = child.wait();
                        return;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_secs(1)),
                }
            }
        });
        Ok(format!(
            "started {} pump --deferred (PID {pid})",
            binary.to_string_lossy()
        ))
    }

    fn interrupt_and_deliver(&mut self, agent: &str, expected: u64) -> Result<Interrupt> {
        let report = ManagedAgents::new(self.client, &self.registry)?
            .interrupt_and_deliver(agent, expected)?;
        Ok(Interrupt {
            pressed: report["interrupted"] == true,
            detail: report["detail"]
                .as_str()
                .unwrap_or("interrupted")
                .to_owned(),
        })
    }
}

impl<A: ManagedApi + ?Sized> ManagedNotifier<'_, A> {
    #[allow(clippy::too_many_arguments)]
    fn queue_notice(
        &self,
        manager: ManagedAgents<'_, A>,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<String> {
        Ok(self
            .queue_notice_identified(
                manager,
                kind,
                coordinator,
                text,
                message_id,
                ttl,
                supersede_key,
            )?
            .0)
    }

    /// [`Self::queue_notice`] with the exact attempt id the copy
    /// stands under, a `-rN` requeue's included.
    #[allow(clippy::too_many_arguments)]
    fn queue_notice_identified(
        &self,
        manager: ManagedAgents<'_, A>,
        kind: SendKind,
        coordinator: &str,
        text: &str,
        message_id: &str,
        ttl: Option<Duration>,
        supersede_key: Option<&str>,
    ) -> Result<(String, String)> {
        // One deadline for every attempt in this call: a requeue after a failed
        // copy keeps the original expiry instead of extending it.
        let not_after = ttl.map(|ttl| {
            crate::agent::now_millis()
                .saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX))
        });
        for attempt in 0..=NOTICE_REQUEUE_ATTEMPTS {
            let attempt_id = attempt_message_id(message_id, attempt);
            // A previous attempt may have queued this batch just before the watcher
            // was stopped; the recorded ID proves it either way.
            match manager.message_state(coordinator, &attempt_id) {
                Ok(Some(QueueMessageState::Pending)) => {
                    return Ok(("already-queued".to_owned(), attempt_id))
                }
                Ok(Some(QueueMessageState::Processed)) => {
                    return Ok(("already-delivered".to_owned(), attempt_id));
                }
                // Still crossing the injection barrier: neither sent nor lost yet.
                // Keep the batch and recheck next pass instead of forgetting it.
                Ok(Some(QueueMessageState::Inflight)) => {
                    return Err(fail(
                        "the notice is still in flight in the coordinator's queue; will recheck",
                    ));
                }
                // Quarantined as possibly submitted: that ID can never deliver, so
                // fall through to the next re-queue ID rather than dropping the
                // notice. A repeated notice is a lesser harm than a lost one.
                Ok(Some(QueueMessageState::Failed)) => continue,
                // Someone cancelled the notice, or it expired: it is not sent again.
                Ok(Some(QueueMessageState::Cancelled)) => {
                    return Ok(("cancelled".to_owned(), attempt_id))
                }
                Ok(None) => {
                    let result = manager.send_identified(
                        coordinator,
                        text,
                        DrainOptions {
                            ready_timeout: Duration::from_secs(NOTICE_READY_SECONDS),
                            deliver_while_working: true,
                            not_after,
                            ..DrainOptions::of_kind(kind)
                        },
                        Some(&attempt_id),
                        supersede_key,
                    )?;
                    return Ok((
                        if attempt == 0 {
                            result.outcome.as_str().to_owned()
                        } else {
                            format!("requeued-after-failed:{}", result.outcome.as_str())
                        },
                        attempt_id,
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        Err(fail(format!(
            "the notice landed in the coordinator's failed set {NOTICE_REQUEUE_ATTEMPTS} times; giving up this pass"
        )))
    }
}

#[cfg(test)]
#[path = "agent_watch_scale_tests.rs"]
mod scale_tests;

#[cfg(test)]
mod tests {
    // #2874: senders told about their possibly-submitted filings.
    mod sender_notices;
    // #2995: turn-end idle timing and escalating warnings.
    mod idle_escalation;
    // #3014: one digest per recipient, urgent bypass, one turn once.
    mod notice_digest;
    // #3019: best-effort ledger rows for digest sends and notices withdrawn.
    mod digest_ledger;
    // Finished stamps, parked holds, and the pass's designation.
    mod finished;

    #[test]
    fn a_coordinator_that_sent_the_filed_message_gets_one_notice() {
        // #2804 review S3: the sender is skipped when the coordinator notice reaches it anyway,
        // whatever the coordinator is called.
        let options = WatchAgentsOptions {
            coordinator: "coordb".to_owned(),
            ..options()
        };
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut sent_by_coordinator = filing(
            "poison",
            "undeliverable: the prompt text is blank (white space only); nothing was typed",
        );
        sent_by_coordinator.sender = "coordb".to_owned();
        let mut probe = filing_probe(vec![sent_by_coordinator]);
        probe.registered.insert("coordb".to_owned());
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        let to: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
        assert_eq!(to, ["coordb"], "{:?}", notifier.sent);
    }

    /// A probe reporting undelivered filings (#2804) and the agents registered beside them.
    struct FilingProbe {
        filings: Vec<UndeliveredFiling>,
        registered: BTreeSet<String>,
    }

    impl Probe for FilingProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn registered_names(&mut self) -> Option<BTreeSet<String>> {
            Some(self.registered.clone())
        }
        fn undelivered_filings(&mut self) -> Option<Vec<UndeliveredFiling>> {
            Some(self.filings.clone())
        }
    }

    fn filing(id: &str, error: &str) -> UndeliveredFiling {
        UndeliveredFiling {
            agent: "cl-target".to_owned(),
            id: id.to_owned(),
            failed_at: 1_000.0,
            path: PathBuf::from(format!("/queue/failed/{id}.json")),
            excerpt: r"\u{1b}[31mFAILED".to_owned(),
            error: error.to_owned(),
            sender: "cl-sender".to_owned(),
            owner: false,
            reached_pane: None,
        }
    }

    fn filing_probe(filings: Vec<UndeliveredFiling>) -> FilingProbe {
        FilingProbe {
            filings,
            registered: ["cl-target", "cl-sender", "coordinator"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }

    #[test]
    fn an_undeliverable_filing_tells_its_sender_and_the_coordinator_once_each() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = filing_probe(vec![filing(
            "poison",
            "undeliverable: the prompt text is blank (white space only); nothing was typed",
        )]);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(
            report["undelivered"][0]["told"],
            json!(["cl-sender", "coordinator"]),
            "{report}"
        );
        let to: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
        assert_eq!(to, ["cl-sender", "coordinator"]);
        for (_, text, _) in &notifier.sent {
            assert!(
                text.contains("poison") && text.contains("was not delivered"),
                "{text}"
            );
            assert!(
                !text.chars().any(|c| c.is_control() && c != '\n'),
                "{text:?}"
            );
        }
        // Not again, even a day later: no lookback ages these out while the filing exists.
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut state,
            1_060.0 + 86_400.0,
            &options,
        );
        assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
        // Once it leaves failed/ (acked), its record goes too.
        probe.filings.clear();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
        assert!(
            !state
                .quarantines_reported
                .keys()
                .any(|key| key.starts_with(UNDELIVERED_KEY)),
            "{:?}",
            state.quarantines_reported
        );
    }

    #[test]
    fn a_failed_notice_is_retried_for_its_recipient_alone() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier {
            fail_containing: vec!["a message from cl-sender".to_owned()],
            ..RecordingNotifier::default()
        };
        let mut probe = filing_probe(vec![filing(
            "poison",
            "undeliverable: the prompt text is blank (white space only); nothing was typed",
        )]);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(
            report["undelivered"][0]["told"],
            json!(["cl-sender"]),
            "{report}"
        );
        notifier.fail_containing.clear();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_120.0, &options);
        assert_eq!(
            report["undelivered"][0]["told"],
            json!(["cl-sender", "coordinator"]),
            "{report}"
        );
        let to: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
        assert_eq!(
            to,
            ["cl-sender", "coordinator"],
            "the sender is not told twice"
        );
    }

    #[test]
    fn an_out_of_attempts_filing_is_told_to_its_sender_and_the_coordinator() {
        // #2875 G3: a pre-verdict out-of-attempts filing decides nothing, so its
        // notice gives the same-id recheck, never a pane to read.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = filing_probe(vec![filing(
            "spent",
            "out_of_attempts: message spent reached the maximum delivery-attempt count (3 >= 3); \
             it will not be retried",
        )]);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        let to: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
        assert_eq!(to, ["cl-sender", "coordinator"]);
        for (_, text, _) in &notifier.sent {
            assert!(text.contains("ran out of delivery attempts"), "{text}");
            assert!(
                text.contains("does not record whether it reached"),
                "{text}"
            );
            assert!(text.contains("under this same id"), "{text}");
            assert!(text.contains("rechecks arrival"), "{text}");
            assert!(!text.contains("read its pane"), "{text}");
        }
    }

    #[test]
    fn an_out_of_attempts_notice_decides_from_the_recorded_verdict() {
        // #2875 G3: proven-not resends under the same id; unproven rechecks.
        let options = options();
        for (answer, evidence, expect, absent) in [
            (
                "no",
                "nothing was typed",
                "Send it again under this same id",
                "is unproven",
            ),
            (
                "unproven",
                "its stamps do not prove arrival",
                "rechecks arrival before requeueing",
                "It did not reach",
            ),
            (
                "yes",
                "Herdr confirmed the paste",
                "Do not send it again",
                "Send it again under this same id",
            ),
        ] {
            let mut state = WatchState::default();
            let mut notifier = RecordingNotifier::default();
            let mut spent = filing(
                "spent",
                "out_of_attempts: message spent reached the maximum delivery-attempt \
                 count (3 >= 3); it will not be retried",
            );
            spent.reached_pane = Some((answer.to_owned(), evidence.to_owned()));
            let mut probe = filing_probe(vec![spent]);
            watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
            assert_eq!(notifier.sent.len(), 2, "{answer}: {:?}", notifier.sent);
            for (_, text, _) in &notifier.sent {
                assert!(text.contains(expect), "{answer}: {text}");
                assert!(!text.contains(absent), "{answer}: {text}");
                assert!(!text.contains("read its pane"), "{answer}: {text}");
            }
        }
    }

    #[test]
    fn a_menu_hold_and_a_stranded_prompt_are_reported_and_the_drains_own_limits_are_not() {
        // #2804: a refusal of no known kind (a pane stopped in a menu) and a prompt stranded in
        // the editor were silent holds; the drain's own deadline, prompt limit, pacing and a
        // lock another holder kept are not the pane's fault.
        // #3180: a stale slash a working pane holds is named, where a
        // merely busy queue stays silent.
        assert_eq!(
            held_kind(
                "head_of_line_slash_held: slash command goal-1 (/goal) waits for an idle \
                 pane; ordinary prompts behind it pass it: pane w1:p1 did not become \
                 idle/done within 0s; last status=working"
            ),
            Some("slash-held")
        );
        assert_eq!(
            held_kind("pane w1:p2 is blocked; a menu is open; nothing was typed"),
            Some("refused")
        );
        assert_eq!(
            held_kind("pane w1:p2 did not become idle/done within 10s; last status=blocked"),
            Some("refused")
        );
        assert_eq!(
            held_kind(
                "stranded_prompt: pane w1:p2: prompt is still staged in the claude composer \
                 after 3 Enter key press(es) over 5.0s; it was NOT submitted"
            ),
            Some("stranded")
        );
        for limit in [
            "the drain's 30s deadline passed; the rest stay pending",
            "the drain typed its limit of 1 prompt(s); the rest stay pending",
            "burst pacing bound hit: the editor of pane w1:p2 still holds a draft 5s after the \
             previous delivery; the next message was not typed",
            "queue delivery lock stayed held for the drain's 30s lock bound; nothing was typed",
            "pane w1:p2 did not become idle/done within 10s; last status=working",
        ] {
            assert_eq!(held_kind(limit), None, "{limit}");
        }
    }

    #[test]
    fn a_hold_whose_reason_flips_to_a_drain_limit_and_back_is_reported_once() {
        // #2804: a pass that stops on the drain's deadline in the middle of a composer hold does
        // not end that hold's report, so the coordinator is not told again on the next pass.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "cl-flip".to_owned(),
            oldest_seconds: 1_800,
            blocked: Some(UNREADABLE.replace("w16:pD", "w1:p2")),
            senders: vec![sender("01a", "coordinator", "agentctl")],
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        probe.blocked = Some("the drain's 30s deadline passed; the rest stay pending".to_owned());
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
        probe.blocked = Some(UNREADABLE.replace("w16:pD", "w1:p2"));
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
        assert_eq!(notifier.sent.len(), 1, "told again: {:?}", notifier.sent);
    }

    #[test]
    fn a_stranded_prompt_holding_a_queue_is_reported_to_the_coordinator() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "cl-strand".to_owned(),
            oldest_seconds: 1_800,
            blocked: Some(
                "stranded_prompt: pane w1:p2: prompt is still staged in the unknown composer \
                 after 3 Enter key press(es) over 5.0s; it was NOT submitted and is left visible \
                 so it is never typed twice"
                    .to_owned(),
            ),
            senders: vec![sender("01a", "coordinator", "agentctl")],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["held"][0]["kind"], "stranded", "{report}");
        assert_eq!(
            report["held"][0]["told"],
            json!(["coordinator"]),
            "{report}"
        );
        let (_, text, _) = &notifier.sent[0];
        assert!(text.contains("sits unsent in cl-strand's editor"), "{text}");
    }

    #[test]
    fn a_queue_held_behind_unknown_status_is_reported_once_with_a_doctor_hint() {
        // #1603 agentctl-orphaned-harness: unknown is not a busy pane, and a
        // slow probe can wrap it in the drain's deadline words. Past the stale
        // bound either wording is the same hold, told once; working keeps its
        // silence under the same wrapper.
        let unknown = "pane w1:p2 did not become idle/done within 0s; last status=unknown; \
                       gave up after 10.0s (--ready-timeout), holding no lock while waiting \
                       for the pane";
        let deadline_wrapped = format!(
            "the send deadline passed while waiting for the pane to become ready; the prompt \
             stays pending, safe to send again (agentctl send --deadline, or \
             send_deadline_seconds in the registry's settings.json; default 600 s): {unknown}"
        );
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "cl-unknown".to_owned(),
            oldest_seconds: 300,
            blocked: Some(deadline_wrapped.clone()),
            senders: vec![sender("01a", "coordinator", "agentctl")],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["held"], json!([]), "{report}");
        assert!(notifier.sent.is_empty());
        probe.oldest_seconds = 660;
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_360.0, &options);
        assert_eq!(report["held"][0]["kind"], "unknown-status", "{report}");
        assert_eq!(
            report["held"][0]["told"],
            json!(["coordinator"]),
            "{report}"
        );
        assert_eq!(report["queue_drains"][0]["held"], "unknown-status");
        let (_, text, _) = &notifier.sent[0];
        assert!(text.contains("`agentctl doctor`"), "{text}");
        assert!(text.contains("`agentctl attach cl-unknown`"), "{text}");
        assert!(!text.contains("a menu, dialog"), "{text}");
        // The same hold without the deadline wrapper is not told again.
        probe.blocked = Some(unknown.to_owned());
        probe.oldest_seconds = 7_200;
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 7_000.0, &options);
        assert_eq!(report["held"][0]["kind"], "unknown-status", "{report}");
        assert_eq!(report["held"][0]["reported"], true, "{report}");
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        // A working pane is no hold, however the drain wrapped its wait.
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        probe.blocked =
            Some(deadline_wrapped.replace("last status=unknown", "last status=working"));
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 8_000.0, &options);
        assert_eq!(report["held"], json!([]), "{report}");
        assert!(notifier.sent.is_empty());
    }

    #[test]
    fn a_misroute_notice_quotes_its_message_with_control_characters_shown() {
        assert_eq!(
            message_excerpt("[from a via agentctl]\n\u{1b}[31mred\u{1b}[0m words"),
            r"\u{1b}[31mred\u{1b}[0m words"
        );
    }
    use super::*;

    pub(super) fn options() -> WatchAgentsOptions {
        WatchAgentsOptions {
            coordinator: "coordinator".to_owned(),
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            approval: Duration::from_secs(300),
            blocked_check: Duration::ZERO,
            idle: Duration::from_secs(900),
            child_done: Duration::ZERO,
            stall: Duration::from_secs(1800),
            dead: Duration::from_secs(300),
            markers: vec!["DONE:".to_owned(), "BLOCKED:".to_owned()],
            min_notice_interval: Duration::ZERO,
            state_dir: None,
            landing_queue: None,
            delivery_wait: Duration::from_secs(600),
            owner_stuck: Duration::from_secs(300),
            turn: Duration::from_secs(7200),
            untimed_tool: Duration::from_secs(3600),
            auto_deliver: AutoDeliver::off(),
            auto_recover: Vec::new(),
            loop_repeats: 3,
            loop_hold: Duration::from_secs(600),
            step_history: crate::work_state::StepHistory::default(),
            queue_stale: Duration::from_secs(600),
            notice_fallback: Vec::new(),
            standing: Vec::new(),
            health_monitor: None,
            no_bridge_alerts: false,
            bridge_undelivered: Duration::from_secs(300),
            bridge_check_budget: Duration::from_secs(20),
            owner_alarm_bridge: None,
            health_turnover_profile: None,
            // Ordinary digest tests keep their meaning; tier0 tests opt in.
            pacing: agent_queue::pacing::Policy {
                tier0: false,
                ..Default::default()
            },
        }
    }

    #[test]
    fn an_unchanged_json_write_is_skipped_and_counted() {
        // #932: republishing identical bytes must not touch the file at all —
        // each temp+rename+fsync costs far more device write than the bytes.
        let directory = std::env::temp_dir().join(format!(
            "agent-watch-json-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("state.json");
        let value = json!({"agents": {"one": {"reported": true}}});
        let (bytes0, rewritten0, skipped0) = write_counts();
        write_json_file(&path, &value).expect("first write");
        assert!(path.is_file());
        let mtime = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .expect("mtime");
        write_json_file(&path, &value).expect("identical write");
        let (bytes1, rewritten1, skipped1) = write_counts();
        let mtime_after = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .expect("mtime after");
        assert_eq!(mtime, mtime_after, "identical rewrite touched the file");
        assert_eq!(skipped1, skipped0 + 1);
        assert_eq!(rewritten1, rewritten0 + 1);
        assert!(bytes1 > bytes0, "the changed write is counted in bytes");
        write_json_file(&path, &json!({"agents": {}})).expect("changed write");
        let (_, rewritten2, skipped2) = write_counts();
        assert_eq!(
            rewritten2,
            rewritten1 + 1,
            "a real change rewrites exactly once"
        );
        assert_eq!(skipped2, skipped1, "a real change is not a skip");
        fs::remove_dir_all(&directory).expect("cleanup");
    }

    fn failed_turn(status: Option<u64>, kind: &str, at: f64) -> Activity {
        Activity {
            turn_error: Some(crate::harness::transcript::TurnError {
                at,
                status,
                kind: Some(kind.to_owned()),
                transient: Some(false),
                detail: "API Error: Request rejected".to_owned(),
            }),
            ..Activity::default()
        }
    }

    #[test]
    fn an_idle_agent_whose_turn_ended_on_an_api_error_is_raised_with_no_error_on_screen() {
        // #2523: the screen shows only an idle prompt; the transcript says the turn failed.
        let options = options();
        let quiet = Some("\u{276f} \n");
        let mut rate_limited = observation("lane", "idle", quiet);
        rate_limited.harness = Some("claude".to_owned());
        rate_limited.transcript = Some(failed_turn(Some(429), "rate_limit", 1_000.0));
        let found = classify(&rate_limited, &options, &AgentMemory::default(), 1_600.0)
            .expect("an API error that ended the turn is raised");
        assert_eq!(found.kind, EpisodeKind::ApiError);
        assert_eq!(
            found.since,
            Some(1_000.0),
            "the episode starts at the error"
        );
        assert_eq!(
            found.detail,
            "API error (429 rate_limit) ended the turn 10 min ago; idle since: API Error: Request rejected"
        );
        // Any recorded error is the same kind, held for the idle threshold.
        let mut failed = rate_limited.clone();
        failed.transcript = Some(failed_turn(Some(503), "server_error", 1_000.0));
        let found = classify(&failed, &options, &AgentMemory::default(), 1_600.0).unwrap();
        assert_eq!(found.kind, EpisodeKind::ApiError);
        assert_eq!(options.threshold(EpisodeKind::ApiError), options.idle);
        assert!(found
            .detail
            .starts_with("API error (503 server_error) ended the turn"));
        // An error still on screen stays the screen's Stuck cause, which recovery may act on.
        let mut on_screen = rate_limited.clone();
        on_screen.screen = Some("API Error: 429 rate_limit_error\n\u{276f} \n".to_owned());
        assert_eq!(
            classify(&on_screen, &options, &AgentMemory::default(), 1_600.0).map(|f| f.kind),
            Some(EpisodeKind::Stuck(crate::stuck::StuckCause::ApiRateLimit))
        );
        // A working agent, or one with no recorded error, is not this finding.
        let mut working = failed.clone();
        working.status = "working".to_owned();
        assert!(turn_error_finding(&working, 1_600.0).is_none());
        let mut clean = failed;
        clean.transcript = Some(Activity::default());
        assert!(turn_error_finding(&clean, 1_600.0).is_none());
    }

    #[test]
    fn a_withdrawn_model_failure_raises_the_model_error_once_status_reads_idle() {
        // #2838 agentctl-model-failure-idle: the recorded journal shape of a
        // withdrawn-model failure. With status idle (the verified screen
        // proof), the watcher raises it; the next accepted prompt clears it.
        const JOURNAL: &str = include_str!("../testdata/muse-journal-model-failed.jsonl");
        let adapter = crate::harness::adapter("muse").expect("muse adapter");
        let activity = |lines: usize| {
            let all: Vec<&[u8]> = JOURNAL.lines().map(str::as_bytes).collect();
            let mut activity = Activity::default();
            adapter.read_transcript(&all[..lines], &mut activity);
            activity
        };
        let mut row = observation("lane", "idle", Some("\u{276f} \n"));
        row.harness = Some("muse".to_owned());
        // A truncated window: the model request scrolled out, the task
        // stream failure and the terminal remain (#2838 P1d).
        let all: Vec<&[u8]> = JOURNAL.lines().map(str::as_bytes).collect();
        let mut truncated = Activity::default();
        adapter.read_transcript(&all[1..7], &mut truncated);
        row.transcript = Some(truncated);
        let found = turn_error_finding(&row, 1_797_000_100.0)
            .expect("the withdrawn-model failure is raised");
        assert_eq!(found.kind, EpisodeKind::ApiError);
        assert!(
            found.detail.contains("API error (404 failed)"),
            "{}",
            found.detail
        );
        assert!(
            found.detail.contains("model `model-a` does not exist"),
            "{}",
            found.detail
        );
        row.transcript = Some(activity(12));
        assert!(turn_error_finding(&row, 1_797_000_100.0).is_none());
    }

    #[test]
    fn an_api_error_episode_is_reported_once_after_the_idle_threshold() {
        // #2523 end to end through a watch pass: no verdict, no retry banner, only the
        // transcript's record that the turn failed.
        let options = options();
        let idle = || {
            let mut row = observation("lane", "idle", Some("\u{276f} \n"));
            row.harness = Some("muse".to_owned());
            row.transcript = Some(failed_turn(Some(503), "failed", 0.0));
            vec![row]
        };
        let mut probe = ScriptedProbe(vec![idle(), idle(), idle()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let early = pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
        assert!(
            notifier.sent.is_empty(),
            "held for the idle threshold: {early}"
        );
        let due = options.idle.as_secs_f64() + 60.0;
        pass(&mut probe, &mut notifier, &mut state, due, &options);
        let text = notifier
            .sent
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("API error (503 failed) ended the turn"),
            "{text}"
        );
        let sent = notifier.sent.len();
        pass(&mut probe, &mut notifier, &mut state, due + 900.0, &options);
        assert_eq!(notifier.sent.len(), sent, "one notice per episode");
    }

    fn observation(name: &str, status: &str, screen: Option<&str>) -> Observation {
        Observation {
            name: name.to_owned(),
            status: status.to_owned(),
            screen: screen.map(str::to_owned),
            has_delivered: true,
            has_pending: false,
            detail: String::new(),
            recipient: None,
            backlog: crate::turn_state::Backlog::default(),
            work: None,
            progress: None,
            harness: None,
            transcript: None,
            headless: None,
            standing: false,
            pinned: false,
            record_token: None,
            finish_only: false,
            proved_gone: false,
        }
    }

    const HOOKS_DIALOG: &str = "Review plugin hooks\n39 new or changed hooks need your trust\n\n❯ Review hooks\n  Trust all and continue\n  Continue without trusting\n\nUp/Down to choose, Enter to confirm. Esc continues without trusting.\n";

    #[test]
    fn a_managed_muse_lane_at_the_hooks_dialog_is_answered_and_logged() {
        // #1932: the exact dialog in this registry's Muse lane is
        // answered per policy; other harnesses and near-misses are not.
        let base = options();
        let mut state = WatchState::default();
        let mut muse = observation("lane", "blocked", Some(HOOKS_DIALOG));
        muse.harness = Some("muse".to_owned());
        let mut codex = observation("other", "blocked", Some(HOOKS_DIALOG));
        codex.harness = Some("codex".to_owned());
        let mut near = observation(
            "near",
            "blocked",
            Some("Review plugin hooks\nContinue without trusting\n"),
        );
        near.harness = Some("muse".to_owned());
        let mut probe = ScriptedProbe(vec![vec![muse, codex, near]]);
        let mut notifier = RecordingNotifier::default();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &base);
        assert_eq!(notifier.hooks_answers, ["lane"]);
        assert_eq!(report["hooks_trust"].as_array().map(Vec::len), Some(1));
        assert_eq!(report["hooks_trust"][0]["acted"], true);
        assert!(
            report["hooks_trust"][0]["outcome"].as_str().is_some_and(
                |line| line.contains("declined hook trust (39 hooks) per built-in default")
            ),
            "{report}"
        );
        // Check-only reports the dialog and answers nothing.
        let mut state = WatchState::default();
        let mut muse = observation("lane", "blocked", Some(HOOKS_DIALOG));
        muse.harness = Some("muse".to_owned());
        let mut probe = ScriptedProbe(vec![vec![muse]]);
        let mut notifier = RecordingNotifier::default();
        let report = watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut state,
            1_000.0,
            &WatchAgentsOptions {
                check_only: true,
                ..options()
            },
        );
        assert!(notifier.hooks_answers.is_empty());
        assert_eq!(report["hooks_trust"][0]["acted"], false);
    }

    #[test]
    fn an_agent_archived_between_passes_is_dropped_from_every_sweep_and_from_state() {
        // #2222: pass N sees a Muse lane at the hooks dialog and answers
        // it; the lane is then archived with agentctl stop. Pass N+1's
        // probe still returns the stale observation, but the current
        // registry no longer lists the lane: no sweep runs for it, it is
        // not listed, and its watch-state memory is pruned.
        let base = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let dialog_observation = || {
            let mut muse = observation("lane", "blocked", Some(HOOKS_DIALOG));
            muse.harness = Some("muse".to_owned());
            muse
        };
        let mut probe = RegistryProbe {
            registered: vec!["lane".to_owned()],
            seen: vec![dialog_observation()],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &base);
        assert_eq!(notifier.hooks_answers, ["lane"]);
        assert_eq!(report["hooks_trust"].as_array().map(Vec::len), Some(1));
        assert!(state.agents.contains_key("lane"));
        // Archived: the registry no longer lists it, while the probe's
        // stale list still carries the observation.
        probe.registered = Vec::new();
        probe.seen = vec![dialog_observation()];
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &base);
        assert_eq!(
            report["hooks_trust"].as_array().map(Vec::len),
            Some(0),
            "{report}"
        );
        assert_eq!(notifier.hooks_answers, ["lane"], "no second answer");
        assert!(
            !state.agents.contains_key("lane"),
            "archived agent pruned from watch state"
        );
        assert!(
            report["agents"]
                .as_array()
                .is_none_or(|rows| rows.iter().all(|row| row["name"] != "lane")),
            "archived agent is not listed: {report}"
        );
    }

    #[test]
    fn a_hooks_record_that_vanishes_mid_pass_is_silent() {
        // #2222: the observation was current when read, but the record
        // is gone by the time the sweep answers (a stop archived it
        // mid-pass): the sweep returns nothing and reports nothing,
        // where a malformed record would still produce an outcome row.
        let base = options();
        let mut state = WatchState::default();
        let mut muse = observation("lane", "blocked", Some(HOOKS_DIALOG));
        muse.harness = Some("muse".to_owned());
        let mut probe = ScriptedProbe(vec![vec![muse]]);
        let mut notifier = RecordingNotifier {
            hooks_vanish: true,
            ..RecordingNotifier::default()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &base);
        assert_eq!(
            report["hooks_trust"].as_array().map(Vec::len),
            Some(0),
            "{report}"
        );
        assert!(notifier.hooks_answers.is_empty());
    }

    struct ScriptedProbe(Vec<Vec<Observation>>);

    impl Probe for ScriptedProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(if self.0.is_empty() {
                Vec::new()
            } else {
                self.0.remove(0)
            })
        }
    }

    /// A probe over a registry holding exactly `registered`, observing `seen`.
    struct RegistryProbe {
        registered: Vec<String>,
        seen: Vec<Observation>,
    }

    impl Probe for RegistryProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(std::mem::take(&mut self.seen))
        }
        fn registered_names(&mut self) -> Option<BTreeSet<String>> {
            Some(self.registered.iter().cloned().collect())
        }
    }

    fn owed(agent: &str, kind: EpisodeKind, since: f64) -> PendingNotice {
        PendingNotice {
            not_before: None,
            parked_review: false,
            agent: agent.to_owned(),
            kind,
            since,
            detail: format!("{agent} stale detail"),
            next: Vec::new(),
            recipient: None,
            redirected: false,
            redirected_from: None,
            delivery: None,
            retry: Retry::default(),
            idle_level: None,
            due_at: None,
            turn_end_at: None,
            turn_stamp: None,
        }
    }

    #[test]
    fn an_archived_agents_owed_notices_and_memory_are_never_replayed() {
        // #1154 watch-agents-archived: state written while `arch-gone` was live
        // holds its owed idle notice, its owed finish, and its episode memory.
        // The agent has since been archived (not registered; one archived record
        // even says running, which changes nothing). A recreated watcher whose
        // registry holds only `live-one` must send nothing about `arch-gone`.
        let options = options();
        let mut state = WatchState::default();
        state
            .pending
            .push(owed("arch-gone", EpisodeKind::IdleNoVerdict, 100.0));
        state
            .pending
            .push(owed("arch-gone", EpisodeKind::ChildDone, 110.0));
        state
            .pending
            .push(owed("live-one", EpisodeKind::IdleNoVerdict, 120.0));
        state.agents.insert(
            "arch-gone".to_owned(),
            AgentMemory {
                episode: Some(Episode {
                    kind: EpisodeKind::Dead,
                    since: 90.0,
                    notified: false,
                    notified_at: None,
                    turn: None,
                    turn_stamp: None,
                    window: None,
                }),
                ..AgentMemory::default()
            },
        );
        let mut probe = RegistryProbe {
            registered: vec!["live-one".to_owned(), "coordinator".to_owned()],
            seen: vec![observation("live-one", "working", Some("working…"))],
        };
        let mut notifier = RecordingNotifier::default();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert!(
            state.pending.is_empty(),
            "owed notices survive only for registered agents: {report}"
        );
        assert!(
            !state.agents.contains_key("arch-gone"),
            "archived episode memory is dropped: {report}"
        );
        assert!(
            notifier
                .sent
                .iter()
                .all(|(_, text, _)| !text.contains("arch-gone")),
            "nothing about the archived agent is sent: {:?}",
            notifier.sent
        );
        assert!(
            notifier
                .sent
                .iter()
                .any(|(_, text, _)| text.contains("live-one")),
            "the live agent's owed notice is still sent: {:?}",
            notifier.sent
        );
    }

    /// A probe that reports one stale queued prompt, as a drain pass found it.
    struct QueueProbe;

    impl Probe for QueueProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(vec![observation("lane", "idle", None)])
        }
        fn drain_queues(
            &mut self,
            _stale: Duration,
            _check_only: bool,
            _now_millis: u64,
            _pacing_state_dir: Option<Arc<Path>>,
        ) -> Vec<Value> {
            vec![json!({
                "name": "lane", "queued": 2, "typed": 0, "remaining": 2,
                "oldest_seconds": 3600, "stale": true, "drain_error": null,
            })]
        }
    }

    #[test]
    fn a_stale_queued_prompt_is_in_the_report_and_keeps_the_pass_not_ok() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let report = watch_agents_once(
            &mut QueueProbe,
            &mut notifier,
            &mut state,
            1_000.0,
            &options,
        );
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["queue_drains"][0]["name"], "lane");
        assert_eq!(report["queue_drains"][0]["oldest_seconds"], 3600);
    }

    /// A probe whose drain left a queue holding only an item a live drain
    /// still claims, as `drain_pending` reports it (#1434).
    struct InflightProbe {
        age: u64,
        reason: &'static str,
    }

    impl Probe for InflightProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(vec![observation("lane", "idle", None)])
        }
        fn drain_queues(
            &mut self,
            _stale: Duration,
            _check_only: bool,
            _now_millis: u64,
            _pacing_state_dir: Option<Arc<Path>>,
        ) -> Vec<Value> {
            vec![json!({
                "name": "lane", "queued": 0, "typed": 0, "remaining": 0,
                "oldest_seconds": null, "stale": false, "drain_error": null,
                "blocked": null, "inflight": ["live-claim"],
                "inflight_remaining": ["live-claim"], "quarantined": [],
                "reclassified": [], "inflight_ages": {"live-claim": self.age},
                "inflight_bound_seconds": 600, "inflight_reason": self.reason,
            })]
        }
    }

    #[test]
    fn unsettled_inflight_work_keeps_the_pass_not_ok() {
        // #1434: a young live claim is ordinary concurrent delivery and
        // the pass stays ok. Nothing pending and nothing stale stops being
        // healthy once the claim is past the bound, or when the pass
        // couldn't judge it at all.
        let pass = |age: u64, reason: &'static str| {
            let options = options();
            let mut state = WatchState::default();
            let mut notifier = RecordingNotifier::default();
            watch_agents_once(
                &mut InflightProbe { age, reason },
                &mut notifier,
                &mut state,
                1_000.0,
                &options,
            )
        };
        let report = pass(4, "drained");
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(
            report["queue_drains"][0]["inflight_remaining"],
            json!(["live-claim"]),
            "{report}"
        );
        assert_eq!(pass(600, "blocked")["ok"], true);
        assert_eq!(pass(601, "blocked")["ok"], false);
        assert_eq!(pass(4, "unjudged")["ok"], false);
    }

    /// The refusal the incident recorded (#834), verbatim but for the pane.
    const UNREADABLE: &str = "composer_unreadable: pane w16:pD does not show a recognisable \
                              claude composer after 15.0s; ansi_blank=true \
                              scroll_offset_from_bottom=0 working=true interactive_ready=true \
                              foreground_match=true; nothing was typed";

    /// A probe whose queue for `agent` stays held by a scripted refusal, with these senders.
    struct HeldProbe {
        agent: String,
        oldest_seconds: u64,
        blocked: Option<String>,
        senders: Vec<(String, String, String)>,
    }

    impl Probe for HeldProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn drain_queues(
            &mut self,
            stale: Duration,
            _check_only: bool,
            _now_millis: u64,
            _pacing_state_dir: Option<Arc<Path>>,
        ) -> Vec<Value> {
            vec![json!({
                "name": self.agent, "queued": self.senders.len(), "typed": 0,
                "remaining": self.senders.len(), "oldest_seconds": self.oldest_seconds,
                "stale": self.oldest_seconds >= stale.as_secs(), "drain_error": null,
                "blocked": self.blocked,
            })]
        }
        fn queued_senders(&mut self, _agent: &str) -> Vec<(String, String, String)> {
            self.senders.clone()
        }
    }

    fn sender(id: &str, name: &str, route: &str) -> (String, String, String) {
        (id.to_owned(), name.to_owned(), route.to_owned())
    }

    #[test]
    fn a_held_coordinator_queue_is_told_to_its_fallback_and_no_alarm_is_raised() {
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "coordinator".to_owned(),
            oldest_seconds: 660,
            blocked: Some(UNREADABLE.to_owned()),
            senders: vec![sender("01c", "cl-start", "agentctl")],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_360.0, &options);
        let row = &report["held"][0];
        assert_eq!(row["told"], json!(["cl-start", "liaison"]), "{report}");
        assert_eq!(row["notice_to"], "liaison");
        assert!(notifier.alarms.is_empty());
        assert!(notifier.sent.iter().all(|(to, _, _)| to != "coordinator"));
        let (_, text, _) = &notifier.sent[1];
        assert!(text.contains("messages to coordinator are held"), "{text}");
    }

    #[test]
    fn a_coordinator_queue_held_by_an_unreadable_composer_tells_its_local_senders_once() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "coordinator".to_owned(),
            oldest_seconds: 300,
            blocked: Some(UNREADABLE.to_owned()),
            senders: vec![
                sender("01a", "mu-validate", "agentctl"),
                sender("01b", "mu-validate", "agentctl --urgent"),
                sender("01c", "cl-start", "agentctl"),
                sender("tm-1", "agent-utils@lead-host", "agent-teams"),
                sender("tm-2", "agent-utils@lead-host", "agent-teams"),
            ],
        };
        // Five minutes: below --queue-stale-minutes (10), nothing.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["held"], json!([]), "{report}");
        assert!(notifier.sent.is_empty());
        // Past it: each local sender is told, never the coordinator, whose queue is the one held.
        probe.oldest_seconds = 660;
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_360.0, &options);
        assert_eq!(report["ok"], false, "{report}");
        let row = &report["held"][0];
        assert_eq!(row["kind"], "composer-unreadable", "{report}");
        // With no --notice-fallback, the owner alarm is raised too (#844 watch-notice-route).
        assert_eq!(
            row["told"],
            json!(["cl-start", "mu-validate", "owner alarm"]),
            "{report}"
        );
        assert_eq!(notifier.alarms.len(), 1);
        assert_eq!(
            row["remote_senders"],
            json!(["agent-utils@lead-host"]),
            "{report}"
        );
        assert_eq!(report["queue_drains"][0]["held"], "composer-unreadable");
        let recipients: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
        assert_eq!(recipients, ["cl-start", "mu-validate"]);
        let text = &notifier.sent[1].1;
        assert!(
            text.starts_with(
                "[agentctl daemon] 2 of your messages to coordinator have not reached it: \
                 its queue holds 5, the oldest for 11 min"
            ),
            "{text}"
        );
        assert!(
            text.contains("Why: composer_unreadable: pane w16:pD"),
            "{text}"
        );
        assert!(
            text.contains("`agentctl anchor coordinator --replace`"),
            "{text}"
        );
        assert!(notifier.sent[0]
            .1
            .contains("1 of your messages to coordinator has"));
        assert_eq!(notifier.urgent.len(), 2, "sent at watcher rank");
        // One hold is told once, however long it lasts.
        probe.oldest_seconds = 7_200;
        watch_agents_once(&mut probe, &mut notifier, &mut state, 7_000.0, &options);
        assert_eq!(notifier.sent.len(), 2);
        // A different refusal is a new hold.
        probe.blocked = Some(
            "refusing input to agent 'coordinator': the anchored claude process (pid 7) has \
             exited; nothing was typed"
                .to_owned(),
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 7_100.0, &options);
        assert_eq!(report["held"][0]["kind"], "input-refused", "{report}");
        assert_eq!(notifier.sent.len(), 4);
        // Delivered: the hold ends, and a later one is told again.
        probe.oldest_seconds = 0;
        watch_agents_once(&mut probe, &mut notifier, &mut state, 7_200.0, &options);
        assert!(state.held_reported.is_empty());
        probe.oldest_seconds = 900;
        watch_agents_once(&mut probe, &mut notifier, &mut state, 8_200.0, &options);
        assert_eq!(notifier.sent.len(), 6);
    }

    #[test]
    fn a_queue_held_by_a_composer_draft_is_told_to_the_fallback() {
        // The incident's verbatim refusal: a typed digest left in the
        // coordinator's composer refused every later delivery. Past the
        // stale threshold that is a held queue of kind draft, told to the
        // fallback (never the held coordinator itself).
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "coordinator".to_owned(),
            oldest_seconds: 660,
            blocked: Some(
                "pane wV:pM composer already holds unsubmitted text \"may have arrived: tm-1\"; \
                 refusing to append to it; nothing was typed"
                    .to_owned(),
            ),
            senders: vec![sender("01c", "cl-start", "agentctl")],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_360.0, &options);
        let row = &report["held"][0];
        assert_eq!(row["kind"], "draft", "{report}");
        assert_eq!(row["notice_to"], "liaison", "{report}");
        assert!(
            notifier.sent.iter().any(|(to, text, _)| to == "liaison"
                && text.contains("messages to coordinator are held")),
            "{:?}",
            notifier.sent
        );
        assert!(notifier.sent.iter().all(|(to, _, _)| to != "coordinator"));
    }

    #[test]
    fn a_held_worker_queue_tells_the_coordinator_and_a_busy_one_tells_no_one() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "cl-mq".to_owned(),
            oldest_seconds: 1_800,
            blocked: Some(
                "pane w1:p2 did not become idle/done within 10s; last status=working".to_owned(),
            ),
            senders: vec![sender("01a", "coordinator", "agentctl")],
        };
        // Waiting behind a long turn is no refusal: the stale row stays, no one is told.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["held"], json!([]), "{report}");
        assert!(notifier.sent.is_empty());
        probe.blocked = Some(UNREADABLE.replace("w16:pD", "w1:p2"));
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
        assert_eq!(
            report["held"][0]["told"],
            json!(["coordinator"]),
            "{report}"
        );
        let (to, text, _) = &notifier.sent[0];
        assert_eq!(to, "coordinator");
        assert!(
            text.starts_with(
                "[agentctl daemon] messages to cl-mq are held: 1 waiting, the oldest for \
                 30 min, and every attempt types nothing."
            ),
            "{text}"
        );
        assert!(text.contains("`agentctl attach cl-mq`"), "{text}");
        // --check-only reports the hold without telling anyone.
        let check = WatchAgentsOptions {
            check_only: true,
            ..options.clone()
        };
        let mut fresh = WatchState::default();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut fresh, 1_200.0, &check);
        assert_eq!(report["held"][0]["due"], true, "{report}");
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn a_held_queue_tells_the_manager_and_only_the_roles_senders() {
        // The pass decided the worker's manager and designated
        // `coord2`, while the configured sink still names a stale
        // lane. The hold notice goes to the manager, and the stale
        // lane's senders aren't told past whoever the walk chose;
        // the designated coordinator's senders are, whoever the
        // sink is.
        let mut options = options();
        options.coordinator = "stale-sink".to_owned();
        let mut state = WatchState {
            pass_designated: Some("coord2".to_owned()),
            pass_routes: BTreeMap::from([
                ("cl-mq".to_owned(), Some("manager".to_owned())),
                ("stale-sink".to_owned(), Some("manager".to_owned())),
                ("coord2".to_owned(), None),
            ]),
            ..WatchState::default()
        };
        for (agent, told) in [
            ("cl-mq", vec!["manager"]),
            ("stale-sink", vec!["manager"]),
            ("coord2", vec!["cl-start", "stale-sink"]),
        ] {
            let mut probe = HeldProbe {
                agent: agent.to_owned(),
                oldest_seconds: 1_800,
                blocked: Some(UNREADABLE.to_owned()),
                senders: vec![sender("01c", "cl-start", "agentctl")],
            };
            let mut drains = probe.drain_queues(options.queue_stale, false, 0, None);
            let mut notifier = RecordingNotifier::default();
            let rows = report_held_queues(
                &mut probe,
                &mut notifier,
                &mut state,
                &mut drains,
                1_000.0,
                &options,
            );
            assert_eq!(rows[0]["told"], json!(told), "{agent}: {rows:?}");
        }
    }

    #[test]
    fn a_stale_slash_a_working_pane_holds_is_named_once() {
        // #3180: ordinary prompts pass the goal, so what stays stale is
        // the slash itself. The watcher names that head-of-line block
        // instead of treating every busy pass as silent.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "mu-lane".to_owned(),
            oldest_seconds: 1_800,
            blocked: Some(
                "head_of_line_slash_held: slash command goal-1 (/goal) waits for an idle \
                 pane; ordinary prompts behind it pass it: pane w1:p1 did not become \
                 idle/done within 0s; last status=working"
                    .to_owned(),
            ),
            senders: vec![sender("goal-1", "coordinator", "agentctl")],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["held"][0]["kind"], "slash-held", "{report}");
        assert_eq!(report["queue_drains"][0]["held"], "slash-held", "{report}");
        let (to, text, _) = &notifier.sent[0];
        assert_eq!(to, "coordinator");
        assert!(
            text.contains("a slash command to mu-lane is held for an idle pane"),
            "{text}"
        );
        assert!(
            text.contains("ordinary prompts behind it pass it"),
            "{text}"
        );
        assert!(!text.contains("every attempt types nothing"), "{text}");
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
        assert_eq!(report["held"][0]["reported"], true, "{report}");
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn a_queue_held_behind_a_paste_the_pane_never_drew_is_reported_input_stalled() {
        // #1085 muse-send-staged-unsubmitted: Muse stopped reading its terminal; the stranded
        // prompt and every prompt behind it wait, and the coordinator is told why, once.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = HeldProbe {
            agent: "mu-lane".to_owned(),
            oldest_seconds: 900,
            blocked: Some(
                "stranded_prompt: input_stalled: late_paste: pane w1:p2: Muse has not drawn \
                 the pasted prompt within 60s (its editor shows only the start of the prompt), \
                 so it is not taking terminal input; no key was sent and the editor was left \
                 untouched. NOT delivered yet"
                    .to_owned(),
            ),
            senders: vec![sender("01a", "coordinator", "agentctl")],
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["held"][0]["kind"], "input-stalled", "{report}");
        assert_eq!(
            report["held"][0]["told"],
            json!(["coordinator"]),
            "{report}"
        );
        let (to, text, _) = &notifier.sent[0];
        assert_eq!(to, "coordinator");
        assert!(text.contains("messages to mu-lane are held"), "{text}");
        assert!(text.contains("not taking terminal input"), "{text}");
        assert!(text.contains("sends it no key"), "{text}");
        // The same hold is not told again on the next pass.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
        assert_eq!(report["held"][0]["reported"], true, "{report}");
        assert_eq!(notifier.sent.len(), 1);
        // A prompt queued behind it carries the same kind.
        assert_eq!(
            held_kind("input_stalled: pane input stalled: queued behind message 01a, whose paste"),
            Some("input-stalled")
        );
        assert_eq!(
            crate::chat_service::owner_alarm::reason_kind(
                "input_stalled: pane input stalled: queued behind message 01a",
                false
            ),
            "input-stalled"
        );
    }

    /// A probe whose only finding is a scripted wait for the coordinator's lifecycle lock.
    struct JamProbe(Vec<f64>);

    impl Probe for JamProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn delivery_waits(&mut self) -> Vec<(String, Value)> {
            let waited = if self.0.is_empty() {
                0.0
            } else {
                self.0.remove(0)
            };
            if waited == 0.0 {
                return Vec::new();
            }
            vec![(
                "coordinator".to_owned(),
                json!({
                    "holder": {"pid": 11, "comm": "agentctl", "subcommand": "send",
                               "agent": "coordinator"},
                    "waiters": [{"pid": 22, "priority": true, "waiting_seconds": waited,
                                 "comm": "agentctl", "subcommand": "chat"}],
                }),
            )]
        }
    }

    #[test]
    fn a_long_wait_for_an_agents_lock_is_reported_once_per_jam_as_urgent() {
        let mut options = options();
        // The jam is the coordinator's own lock, so its fallback is told (#844).
        options.notice_fallback = vec!["liaison".to_owned()];
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        // 5 min (under the 10 min threshold), 11 min, 12 min, then another sender at the head
        // at 10.5 min (the same jam), cleared, then a new jam at 10 min.
        let mut probe = JamProbe(vec![300.0, 660.0, 720.0, 630.0, 0.0, 600.0]);
        let mut pass = |now: f64, state: &mut WatchState, notifier: &mut RecordingNotifier| {
            watch_agents_once(&mut probe, notifier, state, now, &options)
        };
        let report = pass(1_000.0, &mut state, &mut notifier);
        assert_eq!(report["delivery_waits"][0]["agent"], "coordinator");
        assert!(notifier.sent.is_empty());
        let report = pass(1_360.0, &mut state, &mut notifier);
        assert_eq!(report["delivery_waits"][0]["reported"], true);
        assert_eq!(notifier.sent.len(), 1);
        let (to, text, id) = &notifier.sent[0];
        assert_eq!(to, "liaison");
        assert!(
            text.contains("deliveries to coordinator are waiting"),
            "{text}"
        );
        assert!(text.contains("the longest for 11 min (PID 22 (agentctl chat), priority)"));
        assert!(text.contains("held by PID 11 (agentctl send coordinator)"));
        assert_eq!(id, "agent-watch-jam-coordinator-1360");
        assert_eq!(notifier.urgent, vec![id.clone()]);
        pass(1_420.0, &mut state, &mut notifier);
        pass(1_480.0, &mut state, &mut notifier);
        assert_eq!(notifier.sent.len(), 1, "the same jam is reported once");
        pass(1_540.0, &mut state, &mut notifier);
        assert!(state.jams_reported.is_empty());
        pass(1_600.0, &mut state, &mut notifier);
        assert_eq!(notifier.sent.len(), 2, "a new jam is reported again");
    }

    struct MaskedProbe(Vec<MaskedProcess>);

    impl Probe for MaskedProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn masked_processes(&mut self) -> Vec<MaskedProcess> {
            self.0.clone()
        }
    }

    #[test]
    fn a_process_under_a_masked_path_is_reported_once_per_process() {
        // #2163 interim guard: any process in the session scope counts,
        // one notice per process (PID + start), attributed to its agent.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let hit = MaskedProcess {
            agent: "worker".to_owned(),
            pid: 4242,
            started: 99,
            cwd: "/off/limits/build".to_owned(),
            masked_path: "/off/limits".to_owned(),
        };
        let mut probe = MaskedProbe(vec![hit.clone()]);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["masked_processes"][0]["reported"], true);
        assert_eq!(notifier.sent.len(), 1);
        let (_to, text, _id) = &notifier.sent[0];
        assert!(text.contains("4242"), "{text}");
        assert!(text.contains("/off/limits/build"), "{text}");
        // The same process again: no second notice.
        let mut probe = MaskedProbe(vec![hit.clone()]);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        // A new process (new start time) under the mask: a new notice.
        let mut probe = MaskedProbe(vec![MaskedProcess {
            started: 100,
            ..hit
        }]);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_120.0, &options);
        assert_eq!(notifier.sent.len(), 2);
    }

    /// A probe whose only findings are scripted owner requests waiting and quarantines.
    #[derive(Default)]
    struct DeliveryProbe {
        waiting: Vec<WaitingOwnerPrompt>,
        quarantined: Vec<QuarantinedPrompt>,
    }

    impl Probe for DeliveryProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn waiting_owner_prompts(&mut self) -> Vec<WaitingOwnerPrompt> {
            self.waiting.clone()
        }
        fn quarantined_misroutes(&mut self, since: f64) -> Vec<QuarantinedPrompt> {
            self.quarantined
                .iter()
                .filter(|prompt| prompt.failed_at >= since)
                .cloned()
                .collect()
        }
    }

    fn waiting(agent: &str, id: &str, queued_at: f64, reason: &str) -> WaitingOwnerPrompt {
        WaitingOwnerPrompt {
            agent: agent.to_owned(),
            id: id.to_owned(),
            queued_at,
            reason: Some(reason.to_owned()),
        }
    }

    #[test]
    fn owner_requests_held_past_the_threshold_are_reported_with_the_reason_until_delivered() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let draft = "pane wJ:pGY did not become idle/done within 0s; last status=staged: pane \
                     wJ:pGY: the Muse editor holds a draft that agentctl did not type (41 \
                     characters on 1 row(s)); a person may be typing it";
        let mut probe = DeliveryProbe {
            waiting: vec![
                waiting("coord5", "chat-a", 1_000.0, draft),
                waiting("coord5", "chat-b", 1_100.0, draft),
            ],
            ..DeliveryProbe::default()
        };
        // Four minutes in: not yet.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_240.0, &options);
        assert_eq!(report["owner_waits"][0]["stuck"], false);
        assert_eq!(report["ok"], true);
        assert!(notifier.sent.is_empty());
        // Five minutes: reported, as urgent, with the reason and what to do.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_300.0, &options);
        assert_eq!(report["owner_waits"][0]["reported"], true);
        assert_eq!(report["ok"], false);
        assert_eq!(notifier.sent.len(), 1);
        let (to, text, id) = &notifier.sent[0];
        assert_eq!(to, "coordinator");
        assert!(
            text.contains(
                "the owner's chat messages to coord5 are not being delivered: 1 \
                           request(s) waiting, the oldest for 5 min"
            ),
            "{text}"
        );
        assert!(
            text.contains("a draft that agentctl did not type"),
            "{text}"
        );
        assert!(text.contains("`agentctl attach coord5`"), "{text}");
        assert!(
            text.contains("The next reminder comes in 5 min unless they are delivered"),
            "{text}"
        );
        assert_eq!(notifier.urgent, vec![id.clone()]);
        // Not again within the threshold; again once it has passed.
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_500.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_600.0, &options);
        assert_eq!(notifier.sent.len(), 2, "the alarm repeats until delivered");
        assert!(notifier.sent[1]
            .1
            .contains("2 request(s) waiting, the oldest for 10 min"));
        // The repeat replaced the first copy instead of piling up behind it (#840).
        let first_id = notifier.sent[0].2.clone();
        assert_eq!(
            notifier.withdrawn,
            vec![("coordinator".to_owned(), first_id)]
        );
        // Delivered: the episode ends, and a new one starts its own clock.
        probe.waiting.clear();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_660.0, &options);
        assert!(state.owner_stuck_reported.is_empty());
        assert_eq!(report["ok"], true);
        probe.waiting = vec![waiting("coord5", "chat-c", 1_700.0, "other")];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
        assert_eq!(notifier.sent.len(), 3);
        assert!(
            notifier.sent[2].1.contains("Why: other."),
            "{}",
            notifier.sent[2].1
        );
        // Zero turns the check off.
        let off = WatchAgentsOptions {
            owner_stuck: Duration::ZERO,
            ..options.clone()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 9_000.0, &off);
        assert_eq!(report["owner_waits"], json!([]));
        assert_eq!(notifier.sent.len(), 3);
    }

    #[test]
    fn owner_stuck_notices_back_off_reset_on_a_new_reason_and_replace_the_unread_copy() {
        // #840 watch-notice-backoff, on a fake clock: 2026-11-04 19:00 ET is T0.
        const T0: f64 = 1_793_836_800.0;
        let minute = 60.0;
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let draft = "pane wJ:pGY did not become idle/done within 0s; last status=staged: pane \
                     wJ:pGY: the Muse editor holds a draft that agentctl did not type (9 \
                     characters on 1 row(s))";
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("lane", "chat-a", T0, draft)],
            ..DeliveryProbe::default()
        };
        // Four hours, one pass a minute: notices at 5, 10, 25, 55 and 115 min, then every
        // 3 h (295 min), never every 5 min.
        let mut at = Vec::new();
        for step in 0..=240 {
            let now = T0 + f64::from(step) * minute;
            let before = notifier.sent.len();
            watch_agents_once(&mut probe, &mut notifier, &mut state, now, &options);
            if notifier.sent.len() > before {
                at.push(step);
            }
        }
        assert_eq!(at, [5, 10, 25, 55, 115], "{:?}", notifier.sent);
        // Each names the time (ET) and the age, and says when the next comes.
        let first = &notifier.sent[0].1;
        assert!(
            first.starts_with(
                "[agentctl daemon] 19:05 ET: the owner's chat messages to lane are not \
                 being delivered: 1 request(s) waiting, the oldest for 5 min (since 19:00 ET)."
            ),
            "{first}"
        );
        assert!(
            first.contains("The next reminder comes in 5 min"),
            "{first}"
        );
        assert!(
            notifier.sent[4]
                .1
                .starts_with("[agentctl daemon] 20:55 ET:"),
            "{}",
            notifier.sent[4].1
        );
        assert!(
            notifier.sent[4]
                .1
                .contains("the oldest for 115 min (since 19:00 ET)"),
            "{}",
            notifier.sent[4].1
        );
        assert!(
            notifier.sent[4]
                .1
                .contains("The next reminder comes in 180 min"),
            "{}",
            notifier.sent[4].1
        );
        // Every repeat withdrew the copy before it: one copy at most waits in the queue.
        let ids: Vec<&String> = notifier.sent.iter().map(|(_, _, id)| id).collect();
        let withdrawn: Vec<&String> = notifier.withdrawn.iter().map(|(_, id)| id).collect();
        assert_eq!(withdrawn, ids[..ids.len() - 1].to_vec());
        // A different kind of reason restarts the backoff, one interval after the last notice.
        probe.waiting = vec![waiting(
            "lane",
            "chat-a",
            T0,
            "refusing input to agent 'lane': the anchored claude process (pid 7) has exited",
        )];
        let before = notifier.sent.len();
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut state,
            T0 + 241.0 * minute,
            &options,
        );
        assert_eq!(
            notifier.sent.len(),
            before + 1,
            "115 + 5 is long past: due at once"
        );
        assert!(notifier.sent[before]
            .1
            .contains("The next reminder comes in 5 min"));
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut state,
            T0 + 245.0 * minute,
            &options,
        );
        assert_eq!(notifier.sent.len(), before + 1);
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut state,
            T0 + 246.0 * minute,
            &options,
        );
        assert_eq!(notifier.sent.len(), before + 2, "then 1x, 3x, ... again");
        // Delivered: the episode ends.
        probe.waiting.clear();
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut state,
            T0 + 247.0 * minute,
            &options,
        );
        assert!(state.owner_stuck_backoff.is_empty());
        assert!(state.owner_stuck_reported.is_empty());
    }

    #[test]
    fn a_state_from_an_older_watcher_carries_its_last_notice_into_the_backoff() {
        let options = options();
        let mut state = WatchState::default();
        state
            .owner_stuck_reported
            .insert("lane".to_owned(), 1_000.0);
        let mut notifier = RecordingNotifier::default();
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("lane", "chat-a", 0.0, "a draft is there")],
            ..DeliveryProbe::default()
        };
        // The older watcher told at 1,000 s: the next is one interval later, then 3x.
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
        assert!(notifier.sent.is_empty());
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_300.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert!(notifier.sent[0]
            .1
            .contains("The next reminder comes in 15 min"));
    }

    #[test]
    fn owner_requests_held_only_by_a_busy_agent_or_in_the_coordinators_queue_are_not_repeated() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        // Waiting behind a long turn is no fault.
        let mut state = WatchState::default();
        let mut probe = DeliveryProbe {
            waiting: vec![waiting(
                "lead",
                "chat-a",
                0.0,
                "pane w1:p2 did not become idle/done within 0s; last status=working",
            )],
            ..DeliveryProbe::default()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 3_000.0, &options);
        assert_eq!(report["owner_waits"][0]["stuck"], false);
        assert!(notifier.sent.is_empty());
        // The coordinator's own queue, with no fallback: never queued there; one owner alarm
        // per episode (#844 watch-notice-route).
        probe.waiting = vec![waiting("coordinator", "chat-b", 0.0, "a draft is there")];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 3_000.0, &options);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 3_400.0, &options);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 9_000.0, &options);
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        assert_eq!(notifier.alarms.len(), 1, "{:?}", notifier.alarms);
        probe.waiting.clear();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 9_100.0, &options);
        probe.waiting = vec![waiting(
            "coordinator",
            "chat-c",
            9_100.0,
            "a draft is there",
        )];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 9_500.0, &options);
        assert_eq!(notifier.alarms.len(), 2, "a new episode is alarmed again");
        assert!(notifier.sent.is_empty());
    }

    // ---- #844 watch-notice-route: one notice per episode, never into the stuck queue --------

    /// Run passes every minute from `from` to `to` (Unix seconds, inclusive).
    fn minute_passes(
        probe: &mut DeliveryProbe,
        notifier: &mut RecordingNotifier,
        state: &mut WatchState,
        options: &WatchAgentsOptions,
        from: f64,
        to: f64,
    ) {
        let mut now = from;
        while now <= to {
            watch_agents_once(probe, notifier, state, now, options);
            now += 60.0;
        }
    }

    #[test]
    fn a_two_hour_stuck_coordinator_leaves_one_live_notice_with_its_fallback() {
        let mut options = options();
        options.notice_fallback = vec!["coordinator".to_owned(), "liaison".to_owned()];
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("coordinator", "chat-a", 0.0, "a draft is there")],
            ..DeliveryProbe::default()
        };
        minute_passes(
            &mut probe,
            &mut notifier,
            &mut state,
            &options,
            0.0,
            7_200.0,
        );
        assert!(
            notifier.sent.len() >= 2,
            "repeats replace: {:?}",
            notifier.sent
        );
        assert!(
            notifier.sent.iter().all(|(to, _, _)| to == "liaison"),
            "never the stuck coordinator's own queue: {:?}",
            notifier.sent
        );
        assert_eq!(notifier.live(), BTreeMap::from([("liaison".to_owned(), 1)]));
        assert!(notifier.alarms.is_empty());
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 7_260.0, &options);
        assert_eq!(report["owner_waits"][0]["notice_to"], "liaison");
    }

    #[test]
    fn with_no_route_a_two_hour_episode_raises_one_owner_alarm_and_queues_nothing() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("coordinator", "chat-a", 0.0, "a draft is there")],
            ..DeliveryProbe::default()
        };
        minute_passes(
            &mut probe,
            &mut notifier,
            &mut state,
            &options,
            0.0,
            7_200.0,
        );
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        assert_eq!(notifier.alarms.len(), 1, "{:?}", notifier.alarms);
        let (_, text) = &notifier.alarms[0];
        assert!(
            text.contains("the owner's chat messages to coordinator"),
            "{text}"
        );
        assert!(text.contains("the only alarm while it lasts"), "{text}");
    }

    #[test]
    fn a_failed_owner_alarm_is_retried_on_the_backoff_then_never_repeated() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier {
            alarm_fails: true,
            ..RecordingNotifier::default()
        };
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("coordinator", "chat-a", 0.0, "a draft is there")],
            ..DeliveryProbe::default()
        };
        minute_passes(&mut probe, &mut notifier, &mut state, &options, 0.0, 400.0);
        assert!(notifier.alarms.is_empty());
        notifier.alarm_fails = false;
        minute_passes(
            &mut probe,
            &mut notifier,
            &mut state,
            &options,
            420.0,
            7_200.0,
        );
        assert_eq!(notifier.alarms.len(), 1, "{:?}", notifier.alarms);
        assert!(notifier.sent.is_empty());
    }

    #[test]
    fn a_lane_stuck_beside_a_stuck_coordinator_is_told_elsewhere() {
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = DeliveryProbe {
            waiting: vec![
                waiting("coordinator", "chat-a", 0.0, "a draft is there"),
                waiting("lane", "chat-b", 0.0, "a draft is there"),
            ],
            ..DeliveryProbe::default()
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, 600.0, &options);
        let recipients: Vec<&str> = notifier.sent.iter().map(|(to, _, _)| to.as_str()).collect();
        assert_eq!(recipients, ["liaison", "liaison"], "{:?}", notifier.sent);
        // The fallback stuck too: no agent is left, so each episode raises its one alarm.
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        probe
            .waiting
            .push(waiting("liaison", "chat-c", 0.0, "a draft is there"));
        watch_agents_once(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        assert_eq!(notifier.alarms.len(), 3);
    }

    #[test]
    fn a_repeat_never_queues_beside_a_copy_still_being_typed() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier {
            withdraw_outcome: Some("inflight".to_owned()),
            ..RecordingNotifier::default()
        };
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("lane", "chat-a", 0.0, "a draft is there")],
            ..DeliveryProbe::default()
        };
        minute_passes(
            &mut probe,
            &mut notifier,
            &mut state,
            &options,
            0.0,
            7_200.0,
        );
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        assert_eq!(notifier.sent[0].0, "coordinator");
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 7_260.0, &options);
        assert_eq!(report["owner_waits"][0]["held_back"]["outcome"], "inflight");
        // Once the copy is out of the way, the repeat replaces it.
        notifier.withdraw_outcome = None;
        watch_agents_once(&mut probe, &mut notifier, &mut state, 7_320.0, &options);
        assert_eq!(notifier.sent.len(), 2);
        assert_eq!(
            notifier.live(),
            BTreeMap::from([("coordinator".to_owned(), 1)])
        );
    }

    #[test]
    fn an_ended_episode_withdraws_its_live_notice() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = DeliveryProbe {
            waiting: vec![waiting("lane", "chat-a", 0.0, "a draft is there")],
            ..DeliveryProbe::default()
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert_eq!(
            notifier.live(),
            BTreeMap::from([("coordinator".to_owned(), 1)])
        );
        probe.waiting.clear();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 660.0, &options);
        assert!(notifier.live().is_empty(), "{:?}", notifier.withdrawn);
        assert!(state.owner_stuck_backoff.is_empty());
    }

    #[test]
    fn ladder_escalates_sweep_redraw_then_restart_and_caps_it() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier {
            ladder_fails: true,
            flush_fails: true,
            ..RecordingNotifier::default()
        };
        let mut probe = DeliveryProbe::default();
        let mut blank = observation("lane", "working", Some("   \n\n  "));
        blank.has_pending = true;
        blank.harness = Some("claude".to_owned());
        // Pass 1 sweep fails, pass 2 redraw fails, then age past the ladder
        // window with 3 cycles: restart; a second restart is capped.
        run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            1000.0,
            &options,
        );
        run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            1001.0,
            &options,
        );
        assert_eq!(state.ladders["lane"].cycles, 2);
        // (b) Passes counted by the loop itself, no test-only writes.
        assert_eq!(state.ladders["lane"].passes, 2);
        state.ladders.get_mut("lane").unwrap().cycles = 3;
        // Dry-run by default on first deploy: no restart is executed.
        let dry = run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            1650.0,
            &options,
        );
        assert!(dry.iter().any(|r| r["action"] == "dry-run"), "{dry:?}");
        assert!(notifier.ladder_steps.iter().all(|(s, _)| s != "restart"));
        std::env::set_var("AGENTCTL_LADDER_RESTART", "1");
        let _rows = run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            1700.0,
            &options,
        );
        assert!(
            notifier.ladder_steps.iter().any(|(s, _)| s == "restart"),
            "{:?}",
            notifier.ladder_steps
        );
        assert_eq!(state.ladders["lane"].restarts.len(), 1);
        // A new episode of the same jam (the restarted pane blocks again):
        let entry = state.ladders.get_mut("lane").unwrap();
        entry.cycles = 3;
        entry.acted = false;
        let rows = run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            2400.0,
            &options,
        );
        assert!(
            rows.iter()
                .any(|r| r["detail"].as_str().is_some_and(|d| d.contains("operator"))),
            "{rows:?}"
        );
        // Notices went to the coordinator, never the stuck pane itself.
        assert!(notifier.sent.iter().all(|(to, _, _)| to != "lane"));
        let _ = rows;
    }

    #[test]
    fn ladder_episode_is_kept_until_genuinely_unblocked_and_never_renotifies() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default(); // sweep succeeds
        let mut probe = DeliveryProbe::default();
        let mut blank = observation("lane", "working", Some("   \n\n  "));
        blank.has_pending = true;
        blank.harness = Some("claude".to_owned());
        let clear = observation("lane", "idle", Some("done"));
        // One blocked pass acts (sweep) and notifies once.
        run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            1000.0,
            &options,
        );
        let told = notifier.sent.len();
        assert!(told >= 1);
        assert!(
            state.ladders.contains_key("lane"),
            "episode kept after a successful step"
        );
        // Still blocked: no second action, no second notice.
        run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&blank),
            1001.0,
            &options,
        );
        assert_eq!(
            notifier.sent.len(),
            told,
            "never notify twice in one episode"
        );
        assert_eq!(notifier.flushes.len(), 1, "never act twice in one episode");
        // Two unblocked passes keep it; the third closes it.
        for now in [1002.0, 1003.0] {
            run_recovery_ladder(
                &mut probe,
                &mut notifier,
                &mut state,
                std::slice::from_ref(&clear),
                now,
                &options,
            );
            assert!(state.ladders.contains_key("lane"));
        }
        run_recovery_ladder(
            &mut probe,
            &mut notifier,
            &mut state,
            std::slice::from_ref(&clear),
            1004.0,
            &options,
        );
        assert!(
            !state.ladders.contains_key("lane"),
            "episode closes after 3 unblocked passes"
        );
    }

    #[test]
    fn notice_routes_skip_the_subject_and_jammed_agents() {
        let mut options = options();
        options.notice_fallback = vec!["second".to_owned(), "third".to_owned()];
        let none = BTreeSet::new();
        // No pass decided anything, so the configured sink and the
        // fallbacks answer exactly as they always did.
        let routes = DirectRoutes::default();
        assert_eq!(
            routes.route("lane", &none, &options).as_deref(),
            Some("coordinator")
        );
        assert_eq!(
            routes.route("coordinator", &none, &options).as_deref(),
            Some("second")
        );
        let jammed = BTreeSet::from(["second".to_owned()]);
        assert_eq!(
            routes.route("coordinator", &jammed, &options).as_deref(),
            Some("third")
        );
        options.notice_fallback.clear();
        assert_eq!(routes.route("coordinator", &none, &options), None);

        // A pass that rebuilt the tree routes by the role instead.
        // The lane's manager keeps its direct notice however stale
        // the configured name is, a jammed manager hands it on up
        // the walk rather than to the sink, and the sink only takes
        // what the walk itself sinks.
        options.coordinator = "stale-sink".to_owned();
        let routes = DirectRoutes {
            designated: Some("coord2".to_owned()),
            routes: BTreeMap::from([
                ("lane".to_owned(), Some("manager".to_owned())),
                ("manager".to_owned(), Some("lieutenant".to_owned())),
                ("lieutenant".to_owned(), None),
                ("orphan".to_owned(), None),
            ]),
        };
        assert_eq!(
            routes.route("lane", &none, &options).as_deref(),
            Some("manager")
        );
        let jammed = BTreeSet::from(["manager".to_owned()]);
        assert_eq!(
            routes.route("lane", &jammed, &options).as_deref(),
            Some("lieutenant"),
            "a jammed manager hands the notice on up the walk"
        );
        assert_eq!(
            routes.route("orphan", &none, &options).as_deref(),
            Some("stale-sink"),
            "the configured name still overrides the sink alone"
        );
        assert!(routes.is_coordinator("coord2", &options));
        assert!(
            !routes.is_coordinator("stale-sink", &options),
            "the sink isn't the role"
        );
    }

    #[test]
    fn a_probable_misroute_quarantine_is_reported_once_with_how_to_send_it_again() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let quarantined = |id: &str, failed_at: f64, owner: bool| QuarantinedPrompt {
            agent: "coord5".to_owned(),
            id: id.to_owned(),
            failed_at,
            path: PathBuf::from(format!("/r/agents/coord5/queue/failed/{id}.json")),
            excerpt: "release the lock".to_owned(),
            error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: target shows it".to_owned(),
            owner,
            reached_pane: None,
        };
        let now = 100_000.0;
        let mut probe = DeliveryProbe {
            quarantined: vec![
                quarantined("old", now - 6.0 * 3600.0 - 60.0, false),
                quarantined("lane-1", now - 60.0, false),
                quarantined("chat-9", now - 30.0, true),
            ],
            ..DeliveryProbe::default()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, now, &options);
        // No lookback (#2874): the filing older than the old window is owed its notice too.
        // One recipient's filings batch into a single digest (#2983): the
        // backlog reaches the coordinator as one message, not one per filing.
        assert_eq!(report["quarantines"].as_array().unwrap().len(), 3);
        assert_eq!(
            notifier.sent.len(),
            1,
            "one recipient's filings batch into one digest, however old"
        );
        let digest = &notifier.sent[0].1;
        assert!(
            digest.contains("3 messages to coord5 were quarantined as PROBABLE MISROUTEs"),
            "{digest}"
        );
        for id in ["old", "lane-1", "chat-9"] {
            assert!(
                digest.contains(&format!("- {id}, beginning \"release the lock\"")),
                "{digest}"
            );
            assert!(
                digest.contains(&format!("agentctl receipt coord5 {id}")),
                "{digest}"
            );
        }
        assert!(
            digest.contains("Why: pane wJ:pGY: PROBABLE MISROUTE"),
            "{digest}"
        );
        // A pre-verdict quarantine decides nothing: the notice gives the same-id
        // recheck, whose fresh-peer evidence can still requeue it (#2875 G3).
        assert!(digest.contains("is unproven"), "{digest}");
        assert!(
            digest.contains("resending under this same id rechecks arrival"),
            "{digest}"
        );
        assert!(!digest.contains("jq -r .text"), "{digest}");
        assert_eq!(notifier.urgent.len(), 1);
        watch_agents_once(&mut probe, &mut notifier, &mut state, now + 60.0, &options);
        assert_eq!(notifier.sent.len(), 1, "each quarantine is reported once");
        // A filing that arrives later joins the next pass's digest for its
        // recipient, alone here, so it keeps the single-notice wording.
        probe
            .quarantined
            .push(quarantined("lane-2", now + 90.0, false));
        watch_agents_once(&mut probe, &mut notifier, &mut state, now + 120.0, &options);
        assert_eq!(notifier.sent.len(), 2);
        let single = &notifier.sent[1].1;
        assert!(
            single.contains("a message to coord5 was quarantined as a PROBABLE MISROUTE"),
            "{single}"
        );
        assert!(single.contains("lane-2, beginning"), "{single}");
        assert!(!single.contains("lane-1"), "{single}");
    }

    #[test]
    fn quarantine_digests_batch_per_recipient() {
        // #2983: filings across recipients queue one notice each.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let quarantined = |agent: &str, id: &str, failed_at: f64| QuarantinedPrompt {
            agent: agent.to_owned(),
            id: id.to_owned(),
            failed_at,
            path: PathBuf::from(format!("/r/agents/{agent}/queue/failed/{id}.json")),
            excerpt: "release the lock".to_owned(),
            error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: target shows it".to_owned(),
            owner: false,
            reached_pane: Some(("no".to_owned(), "the target pane shows no trace".to_owned())),
        };
        let now = 100_000.0;
        let mut probe = DeliveryProbe {
            quarantined: vec![
                quarantined("coord5", "a-1", now - 300.0),
                quarantined("coord5", "a-2", now - 200.0),
                quarantined("lane7", "b-1", now - 100.0),
                quarantined("lane7", "b-2", now - 50.0),
                quarantined("lane7", "b-3", now - 10.0),
            ],
            ..DeliveryProbe::default()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, now, &options);
        assert_eq!(report["quarantines"].as_array().unwrap().len(), 5);
        assert_eq!(notifier.sent.len(), 2, "one digest per recipient");
        let coord5 = &notifier.sent[0].1;
        assert!(coord5.contains("2 messages to coord5"), "{coord5}");
        assert!(
            !coord5.contains("(part "),
            "a single-chunk digest has no part suffix: {coord5}"
        );
        assert!(coord5.contains("- a-1, beginning"), "{coord5}");
        assert!(coord5.contains("- a-2, beginning"), "{coord5}");
        // Proven-not filings keep their resend guidance inside the digest.
        assert!(
            coord5.contains("It did not reach coord5's pane"),
            "{coord5}"
        );
        assert!(
            coord5.contains("jq -r .text /r/agents/coord5/queue/failed/a-1.json"),
            "{coord5}"
        );
        let lane7 = &notifier.sent[1].1;
        assert!(lane7.contains("3 messages to lane7"), "{lane7}");
        assert!(lane7.contains("- b-3, beginning"), "{lane7}");
        watch_agents_once(&mut probe, &mut notifier, &mut state, now + 60.0, &options);
        assert_eq!(notifier.sent.len(), 2, "digests are reported once each");
    }

    #[test]
    fn quarantine_digest_chunks_stay_deliverable_and_complete() {
        // #2983: a backlog too large for one notice splits into
        // byte-budgeted chunks, each with full per-filing detail, so
        // no recipient's filings wedge behind an undeliverable text.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let now = 100_000.0;
        let quarantined: Vec<QuarantinedPrompt> = (0..300)
            .map(|index| QuarantinedPrompt {
                agent: "coord5".to_owned(),
                id: format!("bulk-{index:03}"),
                failed_at: now - 1000.0 + index as f64,
                path: PathBuf::from(format!(
                    "/r/agents/coord5/queue/failed/bulk-{index:03}.json"
                )),
                excerpt: "release the lock and then follow the standing checklist through"
                    .to_owned(),
                error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: target shows it".to_owned(),
                owner: false,
                reached_pane: Some((
                    "unproven".to_owned(),
                    "no arrival evidence either way".to_owned(),
                )),
            })
            .collect();
        let mut probe = DeliveryProbe {
            quarantined,
            ..DeliveryProbe::default()
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, now, &options);
        assert!(
            notifier.sent.len() > 1,
            "300 filings split into chunks, got {}",
            notifier.sent.len()
        );
        for (index, (_, text, _)) in notifier.sent.iter().enumerate() {
            assert!(
                text.len() < 33 * 1024,
                "chunk {index} stays near the byte budget: {} bytes",
                text.len()
            );
            assert!(
                text.contains(&format!("(part {} of {})", index + 1, notifier.sent.len())),
                "{text}"
            );
        }
        let joined: String = notifier
            .sent
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for index in [0, 149, 299] {
            assert!(
                joined.contains(&format!("- bulk-{index:03}, beginning")),
                "filing {index} keeps its full line"
            );
            assert!(
                joined.contains(&format!("agentctl receipt coord5 bulk-{index:03}")),
                "filing {index} keeps its verdict guidance"
            );
        }
        assert_eq!(state.quarantines_reported.len(), 300);
        let sent_after_first = notifier.sent.len();
        watch_agents_once(&mut probe, &mut notifier, &mut state, now + 60.0, &options);
        assert_eq!(
            notifier.sent.len(),
            sent_after_first,
            "no chunk is resent on the next pass"
        );
    }

    #[test]
    fn a_failed_quarantine_chunk_leaves_other_chunks_reported() {
        // #2983: one chunk's send failure marks none of its filings,
        // while the chunks that queued stay reported; the retry
        // re-chunks only the unmarked filings.
        let options = options();
        let mut state = WatchState::default();
        let now = 100_000.0;
        let quarantined: Vec<QuarantinedPrompt> = (0..300)
            .map(|index| QuarantinedPrompt {
                agent: "coord5".to_owned(),
                id: format!("bulk-{index:03}"),
                failed_at: now - 1000.0 + index as f64,
                path: PathBuf::from(format!(
                    "/r/agents/coord5/queue/failed/bulk-{index:03}.json"
                )),
                excerpt: "release the lock and then follow the standing checklist through"
                    .to_owned(),
                error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: target shows it".to_owned(),
                owner: false,
                reached_pane: Some((
                    "unproven".to_owned(),
                    "no arrival evidence either way".to_owned(),
                )),
            })
            .collect();
        let mut probe = DeliveryProbe {
            quarantined,
            ..DeliveryProbe::default()
        };
        // Fail only the second chunk's text (its part header).
        let mut notifier = RecordingNotifier {
            fail_containing: vec!["(part 2 of ".to_owned()],
            ..RecordingNotifier::default()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, now, &options);
        let chunks = notifier.sent.len() + 1;
        assert!(chunks > 2, "the backlog splits past two chunks");
        let rows = report["quarantines"].as_array().unwrap();
        let error_rows: Vec<&Value> = rows
            .iter()
            .filter(|row| row.get("error").is_some())
            .collect();
        assert!(
            !error_rows.is_empty(),
            "the failed chunk's rows carry errors"
        );
        for row in &error_rows {
            let key = format!("coord5/{}", row["id"].as_str().unwrap());
            assert!(
                !state.quarantines_reported.contains_key(&key),
                "failed chunk filing {key} stays unmarked"
            );
        }
        assert_eq!(
            state.quarantines_reported.len() + error_rows.len(),
            300,
            "every filing is either reported or in the failed chunk"
        );
        notifier.fail_containing.clear();
        let sent_before_retry = notifier.sent.len();
        watch_agents_once(&mut probe, &mut notifier, &mut state, now + 60.0, &options);
        assert_eq!(
            notifier.sent.len(),
            sent_before_retry + 1,
            "the retry sends only the unmarked filings, re-chunked"
        );
        assert_eq!(state.quarantines_reported.len(), 300);
    }

    #[test]
    fn a_failed_quarantine_digest_marks_nothing_reported() {
        // #2983: a digest whose send fails leaves every filing in it
        // unreported, so the next pass retries the whole digest.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier {
            fail_containing: vec!["PROBABLE MISROUTE".to_owned()],
            ..RecordingNotifier::default()
        };
        let now = 100_000.0;
        let mut probe = DeliveryProbe {
            quarantined: vec![
                QuarantinedPrompt {
                    agent: "coord5".to_owned(),
                    id: "a-1".to_owned(),
                    failed_at: now - 20.0,
                    path: PathBuf::from("/r/agents/coord5/queue/failed/a-1.json"),
                    excerpt: "release the lock".to_owned(),
                    error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: target shows it"
                        .to_owned(),
                    owner: true,
                    reached_pane: Some((
                        "no".to_owned(),
                        "the target pane shows no trace".to_owned(),
                    )),
                },
                QuarantinedPrompt {
                    agent: "coord5".to_owned(),
                    id: "a-2".to_owned(),
                    failed_at: now - 10.0,
                    path: PathBuf::from("/r/agents/coord5/queue/failed/a-2.json"),
                    excerpt: "release the lock".to_owned(),
                    error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: target shows it"
                        .to_owned(),
                    owner: false,
                    reached_pane: None,
                },
            ],
            ..DeliveryProbe::default()
        };
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, now, &options);
        assert!(notifier.sent.is_empty());
        assert!(state.quarantines_reported.is_empty());
        for row in report["quarantines"].as_array().unwrap() {
            assert!(row.get("error").is_some(), "{row}");
        }
        notifier.fail_containing.clear();
        watch_agents_once(&mut probe, &mut notifier, &mut state, now + 60.0, &options);
        assert_eq!(notifier.sent.len(), 1, "the digest retries whole");
        let digest = &notifier.sent[0].1;
        // The owner chat filing keeps its distinct resend wording.
        assert!(
            digest.contains("the owner can send it again in chat"),
            "{digest}"
        );
        assert_eq!(state.quarantines_reported.len(), 2);
    }

    #[test]
    fn an_uncertain_quarantine_tells_the_sender_to_recheck_not_to_read_a_pane() {
        // #1427 agentctl-misroute-false-positive: an unattributable prompt may in fact
        // have been delivered, so the sender must not be told to send it again blind.
        // #2875 G3: the decision procedure is the same-id recheck, never reading a pane.
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = DeliveryProbe {
            quarantined: vec![QuarantinedPrompt {
                agent: "coord5".to_owned(),
                id: "lane-9".to_owned(),
                failed_at: 99_940.0,
                path: PathBuf::from("/r/agents/coord5/queue/failed/lane-9.json"),
                excerpt: "release the lock".to_owned(),
                error: "pane wJ:pGY: PROBABLE MISROUTE, quarantined: prompt for agent \
                        'coord5' cannot be attributed: target shows it, other panes {}; \
                        quarantined without a note"
                    .to_owned(),
                owner: false,
                reached_pane: None,
            }],
            ..DeliveryProbe::default()
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, 100_000.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        let text = &notifier.sent[0].1;
        assert!(text.contains("is unproven"), "{text}");
        assert!(
            text.contains("resending under this same id rechecks arrival"),
            "{text}"
        );
        assert!(text.contains("agentctl receipt coord5 lane-9"), "{text}");
        assert!(!text.contains("read the target pane"), "{text}");
        assert!(
            text.contains("Do not send it again under a new id"),
            "{text}"
        );
    }

    #[derive(Default)]
    struct RecordingNotifier {
        sent: Vec<(String, String, String)>,
        attempts: Vec<String>,
        fail_attempts: usize,
        /// Every send whose text contains one of these fails, however often it is tried.
        fail_containing: Vec<String>,
        /// Ids a `fail_containing` send left in flight in the queue, as
        /// its error says: reached the queue, so never rebatchable.
        inflight: Vec<String>,
        urgent: Vec<String>,
        interrupted: Vec<String>,
        press_nothing: bool,
        /// Agents whose editor draft a flush was attempted for (#731).
        flushes: Vec<String>,
        /// Whether every flush attempt fails (#731).
        flush_fails: bool,
        /// Agents the general backstop pressed Enter in (#1560).
        presses: Vec<String>,
        /// Agents whose hooks dialog the watcher answered (#1932).
        hooks_answers: Vec<String>,
        /// Agents whose permission prompt a refusal was asked for (#2421).
        denials: Vec<String>,
        /// Whether a refusal succeeds; by default this notifier cannot
        /// refuse, as the trait's default (#2421).
        deny_ok: bool,
        /// Whether the manager's own read finds no prompt ("gone") (#2421).
        deny_gone: bool,
        /// The answered agent's record vanished mid-pass (#2222).
        hooks_vanish: bool,
        /// Whether every backstop press fails (#1560).
        press_fails: bool,
        /// Notices withdrawn so a newer one replaces them, as (recipient, message ID) (#840).
        withdrawn: Vec<(String, String)>,
        /// The outcome every withdrawal reports (default `set_aside`) (#844).
        withdraw_outcome: Option<String>,
        /// Owner alarms raised, as (alarm ID, text) (#844).
        alarms: Vec<(String, String)>,
        /// Whether raising an owner alarm fails, as with no route configured (#844).
        alarm_fails: bool,
        /// Expiring notices, as (message ID, ttl, supersede key) (#1157).
        expiring: Vec<(String, Option<Duration>, Option<String>)>,
        /// Ladder steps attempted, as (step, agent).
        ladder_steps: Vec<(String, String)>,
        /// Whether ladder sweep/redraw fail (restart succeeds).
        ladder_fails: bool,
        /// Message IDs proved still queued untyped (#3014).
        waiting: Vec<String>,
        turnovers: Vec<String>,
    }

    impl RecordingNotifier {
        /// Notices queued and not withdrawn since, per recipient: what still waits (#844).
        fn live(&self) -> BTreeMap<String, usize> {
            let mut live = BTreeMap::new();
            for (to, _, id) in &self.sent {
                if !self
                    .withdrawn
                    .iter()
                    .any(|(at, gone)| at == to && gone == id)
                {
                    *live.entry(to.clone()).or_default() += 1;
                }
            }
            live
        }
    }

    impl Notifier for RecordingNotifier {
        fn turnover_coordinator(
            &mut self,
            agent: &str,
            profile: &str,
            _row: &Value,
        ) -> Result<Value> {
            self.turnovers.push(format!("{agent}:{profile}"));
            Ok(json!({"agent": agent, "model": "live-model"}))
        }
        fn deny_permission_prompt(
            &mut self,
            agent: &str,
            expected: &crate::harness_tui::Denial,
        ) -> Result<Option<String>> {
            self.denials.push(agent.to_owned());
            if self.deny_gone {
                return Ok(None);
            }
            if !self.deny_ok {
                return Err(fail("this watcher cannot answer permission prompts"));
            }
            let chosen = expected
                .options
                .iter()
                .find(|option| option.number == expected.deny)
                .map(|option| option.text.clone())
                .unwrap_or_default();
            assert!(
                crate::harness_tui::deny_label(&chosen),
                "the sweep asked to refuse with a non-refusal {chosen:?}"
            );
            Ok(Some(format!(
                "{agent}: chose {chosen:?} on a {}",
                expected.kind
            )))
        }
        fn withdraw(&mut self, recipient: &str, message_id: &str) -> Result<String> {
            let outcome = self
                .withdraw_outcome
                .clone()
                .unwrap_or_else(|| "set_aside".to_owned());
            if outcome != "inflight" {
                self.withdrawn
                    .push((recipient.to_owned(), message_id.to_owned()));
            }
            Ok(outcome)
        }
        fn notice_waiting(&mut self, _recipient: &str, message_id: &str) -> Option<bool> {
            Some(self.waiting.iter().any(|waiting| waiting == message_id))
        }
        fn notice_rebatchable(&mut self, recipient: &str, message_id: &str) -> Option<bool> {
            Some(
                !self.inflight.iter().any(|inflight| inflight == message_id)
                    && !self.waiting.iter().any(|waiting| waiting == message_id)
                    && !self
                        .sent
                        .iter()
                        .any(|(to, _, id)| to == recipient && id == message_id),
            )
        }

        fn owner_alarm(&mut self, text: &str, alarm_id: &str) -> Result<String> {
            if self.alarm_fails {
                return Err(fail("no owner alarm route"));
            }
            self.alarms.push((alarm_id.to_owned(), text.to_owned()));
            Ok("posted to the owner's chat".to_owned())
        }

        fn flush_draft(&mut self, agent: &str) -> Result<String> {
            self.flushes.push(agent.to_owned());
            if self.flush_fails {
                Err(fail("the Enter did not clear the editor"))
            } else {
                Ok("submitted the draft agentctl typed".to_owned())
            }
        }

        fn press_enter(&mut self, agent: &str) -> Result<String> {
            self.presses.push(agent.to_owned());
            if self.press_fails {
                Err(fail("the pane refused the key"))
            } else {
                Ok("pressed Enter".to_owned())
            }
        }

        fn answer_hooks_trust(&mut self, agent: &str) -> Result<Option<String>> {
            if self.hooks_vanish {
                // The record vanished between the pass reading it and
                // the sweep answering (#2222): nothing to do.
                return Ok(None);
            }
            self.hooks_answers.push(agent.to_owned());
            Ok(Some(format!(
                "{agent}: declined hook trust (39 hooks) per built-in default"
            )))
        }

        fn ladder_redraw(&mut self, agent: &str) -> Result<String> {
            self.ladder_steps
                .push(("redraw".to_owned(), agent.to_owned()));
            if self.ladder_fails {
                Err(fail("redraw did not help"))
            } else {
                Ok("redrew".to_owned())
            }
        }

        fn ladder_restart(&mut self, agent: &str) -> Result<String> {
            self.ladder_steps
                .push(("restart".to_owned(), agent.to_owned()));
            Ok("restarted with --resume".to_owned())
        }

        fn interrupt_and_deliver(&mut self, agent: &str, _expected: u64) -> Result<Interrupt> {
            self.interrupted.push(agent.to_owned());
            Ok(Interrupt {
                pressed: !self.press_nothing,
                detail: if self.press_nothing {
                    "the turn moved since the watcher looked; nothing was pressed".to_owned()
                } else {
                    "interrupted the turn after 46 h 54 m and submitted the 4 queued input(s) it put back in the input box".to_owned()
                },
            })
        }

        fn notify_urgent(
            &mut self,
            coordinator: &str,
            text: &str,
            message_id: &str,
        ) -> Result<String> {
            self.urgent.push(message_id.to_owned());
            self.notify(coordinator, text, message_id)
        }

        fn notify_expiring(
            &mut self,
            coordinator: &str,
            text: &str,
            message_id: &str,
            ttl: Option<Duration>,
            supersede_key: Option<&str>,
        ) -> Result<String> {
            self.expiring
                .push((message_id.to_owned(), ttl, supersede_key.map(str::to_owned)));
            self.notify(coordinator, text, message_id)
        }

        fn notify_urgent_expiring(
            &mut self,
            coordinator: &str,
            text: &str,
            message_id: &str,
            ttl: Option<Duration>,
            supersede_key: Option<&str>,
        ) -> Result<String> {
            self.expiring
                .push((message_id.to_owned(), ttl, supersede_key.map(str::to_owned)));
            self.notify_urgent(coordinator, text, message_id)
        }

        fn notify(&mut self, coordinator: &str, text: &str, message_id: &str) -> Result<String> {
            self.attempts.push(message_id.to_owned());
            if self
                .fail_containing
                .iter()
                .any(|part| text.contains(part.as_str()))
            {
                if !self.inflight.iter().any(|inflight| inflight == message_id) {
                    self.inflight.push(message_id.to_owned());
                }
                return Err(fail(
                    "the notice is still in flight in the coordinator's queue; will recheck",
                ));
            }
            if self.fail_attempts > 0 {
                self.fail_attempts -= 1;
                return Err(fail("coordinator unreachable"));
            }
            self.sent.push((
                coordinator.to_owned(),
                text.to_owned(),
                message_id.to_owned(),
            ));
            Ok("pending".to_owned())
        }
    }

    fn pass(
        probe: &mut ScriptedProbe,
        notifier: &mut RecordingNotifier,
        state: &mut WatchState,
        now: f64,
        options: &WatchAgentsOptions,
    ) -> Value {
        watch_agents_once(probe, notifier, state, now, options)
    }

    /// A probe whose only read is the coordinator's own screen (#1158).
    struct CoordScreenProbe(Vec<Option<String>>);

    impl Probe for CoordScreenProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn coordinator_screen(&mut self) -> Option<(String, Option<String>, String)> {
            let screen = if self.0.is_empty() {
                None
            } else {
                self.0.remove(0)
            };
            screen.map(|screen| ("coordinator".to_owned(), Some("claude".to_owned()), screen))
        }
    }

    const QUESTION_SCREEN: &str = "──────\nMay I delete the inactive swap file?\n❯ 1. Delete it\n  2. Keep it\nEnter to select · ↑/↓ to navigate · Esc to cancel\n";

    // A captured Claude hook confirmation (#1784): no "Enter to select"
    // footer, so the generic form reader called it unrecognizable and the
    // pane froze for hours with no notice.
    const HOOK_SCREEN: &str = "──────\nHook PreToolUse:Bash requires confirmation\nRunning this command may delete files: rm -rf build\nDo you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel · Tab to amend\n";

    #[test]
    fn a_hook_confirmation_is_a_recognized_owner_only_block() {
        let (kind, detail) = blocked_finding_for(HOOK_SCREEN, Some("claude"))
            .expect("a hook confirmation blocks and is named");
        assert_eq!(kind, EpisodeKind::ApprovalPrompt);
        assert!(detail.contains("Hook PreToolUse:Bash"), "{detail}");
        assert!(
            detail.contains("Running this command may delete files"),
            "the notice names the first line of the reason: {detail}"
        );
        assert!(
            !detail.contains("not recognizable"),
            "the prompt is recognizable now: {detail}"
        );
        // It is never answered through agentctl.
        let view = crate::harness_tui::harness_tui(Some("claude"))
            .expect("claude adapter")
            .classify(HOOK_SCREEN);
        let question = view.question.expect("recognized question");
        assert_eq!(view.state, crate::harness_tui::State::BlockingQuestion);
        let error = crate::harness_tui::harness_tui(Some("claude"))
            .expect("claude adapter")
            .answer_plan(&question, Some(1), None)
            .expect_err("a hook confirmation is never answered automatically");
        assert!(error.contains("owner-only"), "{error}");
    }

    #[test]
    fn a_muse_context_death_is_a_coordinator_blocked_finding() {
        // #3100: the dedicated coordinator check saw only prompts, so a
        // context-dead coordinator raised nothing all night. Notify-only:
        // this finding restarts nobody.
        let screen = include_str!("../testdata/stuck/muse-context-length.txt");
        let (kind, detail) =
            blocked_finding_for(screen, Some("muse")).expect("context death blocks");
        assert_eq!(
            kind,
            EpisodeKind::Stuck(crate::stuck::StuckCause::ContextLength)
        );
        assert!(detail.contains("context-length"), "{detail}");
        let chain = include_str!("../testdata/stuck/muse-provider-chain.txt");
        let (kind, detail) =
            blocked_finding_for(chain, Some("muse")).expect("a provider chain blocks");
        assert!(kind.is_blocked());
        assert!(
            detail.contains("2 model-failed rows"),
            "repeated pink rows are named: {detail}"
        );
    }

    #[test]
    fn a_question_dialog_is_a_blocked_finding_for_its_harness() {
        let (kind, detail) = blocked_finding_for(QUESTION_SCREEN, Some("claude"))
            .expect("a Claude question form blocks");
        assert_eq!(kind, EpisodeKind::ApprovalPrompt);
        assert!(detail.contains("swap file"), "{detail}");
        assert!(
            blocked_finding_for("❯ \n  esc to interrupt", Some("claude")).is_none(),
            "a working composer is not blocked"
        );
        // The approval table still reads without a harness form.
        assert!(blocked_finding_for("Do you want to proceed?\n", None)
            .is_some_and(|(kind, _)| kind.is_blocked()));
    }

    #[test]
    fn a_hook_confirmation_pages_the_owner_in_chat_once_per_prompt() {
        // #1784: the coordinator cannot answer a hook confirmation, so the
        // pass alarms the owner in chat at once, naming the agent and the
        // first reason line; the same prompt does not page again in window.
        let hook_observation = |screen: &'static str| {
            let mut row = observation("liaison", "blocked", Some(screen));
            row.harness = Some("claude".to_owned());
            row
        };
        // Since #2421 only an agent whose policy reports (never refuses) a
        // prompt pages the owner; the default policy refuses it instead.
        let mut probe = PolicyProbe::new(
            vec![
                vec![hook_observation(HOOK_SCREEN)],
                vec![hook_observation(HOOK_SCREEN)],
            ],
            report_policy(),
        );
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let options = options();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(notifier.alarms.len(), 1, "{report}");
        let (alarm_id, text) = &notifier.alarms[0];
        assert!(
            alarm_id.starts_with("agent-watch-hook-liaison-"),
            "{alarm_id}"
        );
        assert!(text.contains("liaison"), "{text}");
        assert!(
            text.contains("Running this command may delete files"),
            "the owner is told the first reason line: {text}"
        );
        assert!(
            text.contains("Only you can answer this in that pane"),
            "{text}"
        );
        assert_eq!(
            report["hook_confirmations"][0]["reported"], true,
            "{report}"
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_030.0, &options);
        assert_eq!(
            notifier.alarms.len(),
            1,
            "the same prompt is rate-limited per prompt: {report}"
        );
    }

    /// A scripted probe whose agents all carry one permission policy, with
    /// visible screens for the quick check (#2421).
    struct PolicyProbe {
        inner: ScriptedProbe,
        policy: crate::profiles::PermissionPolicy,
        screens: Vec<(String, String)>,
        harness: Option<String>,
    }

    impl PolicyProbe {
        fn new(passes: Vec<Vec<Observation>>, policy: crate::profiles::PermissionPolicy) -> Self {
            Self {
                inner: ScriptedProbe(passes),
                policy,
                screens: Vec::new(),
                harness: Some("claude".to_owned()),
            }
        }
    }

    impl Probe for PolicyProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            self.inner.observe()
        }
        fn permission_policy(&self, _agent: &str) -> crate::profiles::PermissionPolicy {
            self.policy.clone()
        }
        fn visible_screens(&mut self) -> Vec<(String, String)> {
            self.screens.clone()
        }
        fn agent_harness(&self, _agent: &str) -> Option<String> {
            self.harness.clone()
        }
    }

    fn report_policy() -> crate::profiles::PermissionPolicy {
        crate::profiles::PermissionPolicy {
            deny: false,
            ..crate::profiles::PermissionPolicy::default()
        }
    }

    fn claude_at(name: &str, screen: &str) -> Observation {
        let mut row = observation(name, "blocked", Some(screen));
        row.harness = Some("claude".to_owned());
        row
    }

    const PERMISSION_SCREEN: &str = "────────────────────────────────────────\n Bash command\n rm -rf /work/project/victim\n Permission rule Bash requires confirmation for this command.\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n Esc to cancel · Tab to amend\n";

    #[test]
    fn a_permission_prompt_is_refused_once_the_bound_passes_never_before() {
        // #2421: the same prompt shown for the agent's bound (default 60 s)
        // is refused with its refusing option; the agent is queued a note
        // and its manager one FYI line; nothing happens before the bound.
        let passes = (0..4)
            .map(|_| vec![claude_at("lane", HOOK_SCREEN)])
            .collect();
        let mut probe = PolicyProbe::new(passes, crate::profiles::PermissionPolicy::default());
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "waiting",
            "{report}"
        );
        assert_eq!(report["permission_denials"][0]["kind"], "hook-confirmation");
        assert!(notifier.denials.is_empty());
        assert!(
            notifier.alarms.is_empty(),
            "nobody is asked: {:?}",
            notifier.alarms
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_059.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "waiting",
            "{report}"
        );
        assert!(notifier.denials.is_empty(), "not before the bound");
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "denied",
            "{report}"
        );
        assert_eq!(notifier.denials, ["lane"]);
        assert!(state.permission_denials.is_empty());
        let note = notifier
            .sent
            .iter()
            .find(|(to, _, id)| to == "lane" && id.starts_with("agent-watch-deny-lane-"))
            .expect("a note to the refused agent");
        assert!(note.1.contains("Nothing ran"), "{}", note.1);
        assert!(
            note.1
                .contains("Hook PreToolUse:Bash requires confirmation"),
            "{}",
            note.1
        );
        let fyi = notifier
            .sent
            .iter()
            .find(|(to, _, id)| to == "coordinator" && id.starts_with("agent-watch-deny-fyi-lane-"))
            .expect("one FYI line to the manager");
        assert!(
            fyi.1
                .starts_with("[agentctl daemon] FYI lane: refused a hook-confirmation"),
            "{}",
            fyi.1
        );
        assert!(!fyi.1.contains('\n'), "one line: {}", fyi.1);
        assert!(
            notifier.alarms.is_empty(),
            "never a question: {:?}",
            notifier.alarms
        );
    }

    #[test]
    fn the_bound_comes_from_the_policy_and_a_different_prompt_restarts_it() {
        let policy = crate::profiles::PermissionPolicy {
            deny_after_s: 300,
            ..crate::profiles::PermissionPolicy::default()
        };
        let passes = vec![
            vec![claude_at("lane", HOOK_SCREEN)],
            vec![claude_at("lane", PERMISSION_SCREEN)],
            vec![claude_at("lane", PERMISSION_SCREEN)],
            vec![claude_at("lane", PERMISSION_SCREEN)],
        ];
        let mut probe = PolicyProbe::new(passes, policy);
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        // A different prompt at 1 200 s starts its own clock.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
        assert_eq!(
            report["permission_denials"][0]["kind"], "permission",
            "{report}"
        );
        assert_eq!(
            report["permission_denials"][0]["action"], "waiting",
            "{report}"
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_400.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "waiting",
            "{report}"
        );
        assert!(notifier.denials.is_empty());
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_500.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "denied",
            "{report}"
        );
        assert_eq!(notifier.denials, ["lane"]);
    }

    #[test]
    fn a_report_policy_or_check_only_refuses_nothing() {
        let passes = (0..2)
            .map(|_| vec![claude_at("lane", HOOK_SCREEN)])
            .collect();
        let mut probe = PolicyProbe::new(passes, report_policy());
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "reported",
            "{report}"
        );
        assert!(notifier.denials.is_empty());
        let passes = (0..2)
            .map(|_| vec![claude_at("lane", HOOK_SCREEN)])
            .collect();
        let mut probe = PolicyProbe::new(passes, crate::profiles::PermissionPolicy::default());
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let check_only = WatchAgentsOptions {
            check_only: true,
            ..options
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &check_only);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &check_only);
        assert_eq!(report["permission_denials"][0]["action"], "due", "{report}");
        assert!(notifier.denials.is_empty());
    }

    #[test]
    fn an_unrecognised_prompt_is_reported_and_never_refused() {
        // A folder trust dialog and a bare approval line block, so the
        // blocked-prompt notice reports them, but no recogniser accepts
        // them, so nothing is refused; a Codex screen likewise.
        let trust = "────────────────────────────────────────\n Do you trust the files in this folder?\n ❯ 1. Yes, proceed\n   2. No, exit\n Enter to confirm · Esc to exit\n";
        let mut codex = claude_at("cx", HOOK_SCREEN);
        codex.harness = Some("codex".to_owned());
        let passes = (0..2)
            .map(|_| {
                vec![
                    claude_at("lane", trust),
                    codex.clone(),
                    claude_at("bare", "Do you want to proceed?\n"),
                ]
            })
            .collect();
        let mut probe = PolicyProbe::new(passes, crate::profiles::PermissionPolicy::default());
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 5_000.0, &options);
        assert!(notifier.denials.is_empty(), "{report}");
        assert_eq!(
            report["permission_denials"].as_array().map(Vec::len),
            Some(0),
            "{report}"
        );
        assert!(state.permission_denials.is_empty());
    }

    #[test]
    fn a_refusal_that_fails_is_retried_once_then_left_to_the_notice_and_the_owner() {
        let passes = (0..5)
            .map(|_| vec![claude_at("lane", HOOK_SCREEN)])
            .collect();
        let mut probe = PolicyProbe::new(passes, crate::profiles::PermissionPolicy::default());
        let mut notifier = RecordingNotifier::default(); // cannot refuse
        let mut state = WatchState::default();
        let options = options();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "failed",
            "{report}"
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_070.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "retry-wait",
            "{report}"
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_090.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "failed",
            "{report}"
        );
        assert_eq!(notifier.denials, ["lane", "lane"]);
        // Out of attempts: the hook confirmation pages the owner as before
        // #2421, in the same pass, since nothing else will end it; later
        // passes give up refusing and the alarm keeps its rate limit.
        assert_eq!(notifier.alarms.len(), 1, "{report}");
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_120.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "gave-up",
            "{report}"
        );
        assert_eq!(notifier.denials.len(), 2);
        assert_eq!(notifier.alarms.len(), 1, "{report}");
    }

    #[test]
    fn the_quick_check_refuses_a_due_prompt_between_passes() {
        let mut probe = PolicyProbe::new(Vec::new(), crate::profiles::PermissionPolicy::default());
        probe.screens = vec![("lane".to_owned(), PERMISSION_SCREEN.to_owned())];
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        let first = check_blocked(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert!(notifier.denials.is_empty(), "{first:?}");
        let row = check_blocked(&mut probe, &mut notifier, &mut state, 1_061.0, &options)
            .expect("a report row");
        assert_eq!(row["permission_denials"][0]["action"], "denied", "{row}");
        assert_eq!(notifier.denials, ["lane"]);
    }

    #[test]
    fn a_coordinator_at_a_refusable_prompt_is_refused_not_paged() {
        let mut probe = CoordScreenProbe(vec![
            Some(PERMISSION_SCREEN.to_owned()),
            Some(PERMISSION_SCREEN.to_owned()),
        ]);
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1_000.0, &options)
                .expect("a blocked row");
        assert_eq!(row["will_deny"], true, "{row}");
        assert!(
            notifier.sent.is_empty(),
            "nobody paged: {:?}",
            notifier.sent
        );
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1_060.0, &options)
                .expect("a blocked row");
        assert_eq!(row["permission_denials"][0]["action"], "denied", "{row}");
        assert_eq!(notifier.denials, ["coordinator"]);
    }

    #[test]
    fn an_unreadable_policy_reports_and_never_refuses() {
        // Review finding 4: an unreadable record or profiles.json must not
        // become the refusing default over a `report` it could not read.
        let policy = policy_or_report("lane", Err("profiles.json: bad".to_owned()));
        assert!(!policy.deny, "{policy:?}");
        assert!(policy.source.contains("unreadable"), "{}", policy.source);
        let read = policy_or_report("lane", Ok(report_policy()));
        assert!(!read.deny);
        let passes = (0..2)
            .map(|_| vec![claude_at("lane", HOOK_SCREEN)])
            .collect();
        let mut probe = PolicyProbe::new(passes, policy);
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 2_000.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "reported",
            "{report}"
        );
        assert!(notifier.denials.is_empty());
        assert!(
            !notifier.alarms.is_empty(),
            "the owner is paged as before: {report}"
        );
    }

    #[test]
    fn a_coordinator_that_cannot_be_refused_is_paged_at_once() {
        // Review finding 2: an adopted coordinator (report-only policy)
        // or one whose refusals keep failing is paged, never left waiting.
        struct ReportingCoordinator(CoordScreenProbe);
        impl Probe for ReportingCoordinator {
            fn observe(&mut self) -> Result<Vec<Observation>> {
                Ok(Vec::new())
            }
            fn coordinator_screen(&mut self) -> Option<(String, Option<String>, String)> {
                self.0.coordinator_screen()
            }
            fn permission_policy(&self, _agent: &str) -> crate::profiles::PermissionPolicy {
                report_policy()
            }
        }
        let mut probe =
            ReportingCoordinator(CoordScreenProbe(vec![Some(PERMISSION_SCREEN.to_owned())]));
        let mut notifier = RecordingNotifier {
            deny_ok: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1_000.0, &options)
                .expect("a blocked row");
        assert!(row.get("will_deny").is_none(), "{row}");
        assert_eq!(notifier.sent.len(), 1, "paged at once: {:?}", notifier.sent);
        assert!(notifier.denials.is_empty());
        // A refusable coordinator whose refusals fail is paged once the
        // attempts run out.
        let screens = (0..4).map(|_| Some(PERMISSION_SCREEN.to_owned())).collect();
        let mut probe = CoordScreenProbe(screens);
        let mut notifier = RecordingNotifier::default(); // every refusal fails
        let mut state = WatchState::default();
        for at in [1_000.0, 1_060.0, 1_100.0] {
            let row =
                report_coordinator_blocked(&mut probe, &mut notifier, &mut state, at, &options);
            assert!(notifier.sent.is_empty(), "{row:?}");
        }
        assert_eq!(notifier.denials.len(), 2);
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1_140.0, &options)
                .expect("a blocked row");
        assert!(row.get("will_deny").is_none(), "{row}");
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    }

    #[test]
    fn a_prompt_the_manager_keeps_reading_as_gone_still_reaches_the_owner() {
        // Second review, finding 3: the watcher's screen and the manager's
        // read disagree (different fingerprints), so every refusal finds
        // "nothing to refuse". The attempt still counts and the entry is
        // kept, so the prompt is handed back to the alarm, never parked.
        let passes = (0..5)
            .map(|_| vec![claude_at("lane", HOOK_SCREEN)])
            .collect();
        let mut probe = PolicyProbe::new(passes, crate::profiles::PermissionPolicy::default());
        let mut notifier = RecordingNotifier {
            deny_gone: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let options = options();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "gone",
            "{report}"
        );
        assert_eq!(state.permission_denials["lane"].attempts, 1);
        assert!(notifier.alarms.is_empty(), "{:?}", notifier.alarms);
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_090.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "gone",
            "{report}"
        );
        assert_eq!(notifier.denials.len(), 2);
        assert_eq!(
            notifier.alarms.len(),
            1,
            "handed back after attempt 2: {report}"
        );
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_120.0, &options);
        assert_eq!(
            report["permission_denials"][0]["action"], "gave-up",
            "{report}"
        );
        assert_eq!(notifier.denials.len(), 2);
        // Once the prompt really leaves, the entry goes with it.
        let mut probe = PolicyProbe::new(
            vec![vec![claude_at("lane", "❯ \n")]],
            crate::profiles::PermissionPolicy::default(),
        );
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
        assert!(state.permission_denials.is_empty());
    }

    #[test]
    fn a_claude_pane_quoting_the_muse_peer_dialog_is_never_refused() {
        // coordb's live report (2026-11-27): a running watcher read a Claude
        // pane quoting the Muse peer-dialog detector as a peer prompt. The
        // deny sweep picks its recogniser by the agent's harness, and no
        // recogniser accepts the quote: no attempt, no key, no row. Since
        // #2436 the full pass makes no approval-prompt episode of it
        // either (another kind is the working screen's own business), and
        // the recorded dialog itself on a Claude observation proves the
        // harness reaches the gate, where the quote's shape alone would
        // already fail.
        let quote = include_str!("../tests/fixtures/tui/claude-quoting-muse-peer.txt");
        let peer = include_str!("../testdata/muse-busy/muse-peer-approval.txt");
        for (harness, screen) in [("claude", quote), ("muse", quote), ("claude", peer)] {
            let passes = (0..3)
                .map(|_| {
                    let mut row = observation("lane", "working", Some(screen));
                    row.harness = Some(harness.to_owned());
                    vec![row]
                })
                .collect();
            let mut probe = PolicyProbe::new(passes, crate::profiles::PermissionPolicy::default());
            let mut notifier = RecordingNotifier {
                deny_ok: true,
                ..RecordingNotifier::default()
            };
            let mut state = WatchState::default();
            let options = options();
            for at in [1_000.0, 1_100.0, 1_200.0] {
                let report = watch_agents_once(&mut probe, &mut notifier, &mut state, at, &options);
                assert_eq!(
                    report["permission_denials"].as_array().map(Vec::len),
                    Some(0),
                    "{harness}: {report}"
                );
                assert!(
                    state.agents["lane"]
                        .episode
                        .as_ref()
                        .map(|episode| episode.kind)
                        != Some(EpisodeKind::ApprovalPrompt),
                    "{harness}: {report}"
                );
            }
            assert!(notifier.denials.is_empty(), "{harness}");
            assert!(state.permission_denials.is_empty(), "{harness}");
        }
    }

    #[test]
    fn a_pending_refusal_for_an_agent_no_longer_registered_is_pruned() {
        // Review finding 7.
        let mut state = WatchState::default();
        state.permission_denials.insert(
            "gone".to_owned(),
            DenialEntry {
                prompt: "f".to_owned(),
                since: 1.0,
                attempts: 1,
                last_attempt: Some(2.0),
            },
        );
        let mut probe = RegistryProbe {
            registered: vec!["coordinator".to_owned()],
            seen: Vec::new(),
        };
        let mut notifier = RecordingNotifier::default();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options());
        assert!(state.permission_denials.is_empty());
    }

    #[test]
    fn a_blocked_coordinator_pages_the_fallback_never_itself() {
        let mut probe = CoordScreenProbe(vec![
            Some(QUESTION_SCREEN.to_owned()),
            Some(QUESTION_SCREEN.to_owned()),
            Some("❯ ".to_owned()),
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        options.min_notice_interval = Duration::from_secs(600);

        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1000.0, &options)
                .expect("a blocked row");
        assert_eq!(row["blocked"], true);
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        assert_eq!(
            notifier.sent[0].0, "liaison",
            "never the blocked coordinator"
        );
        assert!(
            notifier.sent[0]
                .1
                .contains("waiting at a question or permission prompt"),
            "{}",
            notifier.sent[0].1
        );
        assert!(
            notifier.sent[0].1.contains("swap file"),
            "{}",
            notifier.sent[0].1
        );
        assert!(notifier.alarms.is_empty());

        // Still blocked inside the window: no second page.
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1100.0, &options)
                .expect("still blocked");
        assert_eq!(row["blocked"], true);
        assert_eq!(notifier.sent.len(), 1);

        // Unblocked: the episode clears and is not repeated.
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1200.0, &options)
                .expect("a cleared row");
        assert_eq!(row["blocked"], false);
        assert!(state.coordinator_blocked_since.is_none());
    }

    #[test]
    fn a_context_dead_coordinator_is_not_told_to_answer_a_prompt() {
        // #3100: the notice names a typed failure, never a prompt to answer.
        let mut probe = CoordScreenProbe(vec![Some(
            include_str!("../testdata/stuck/muse-context-length.txt").to_owned(),
        )]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1000.0, &options)
                .expect("a blocked row");
        assert_eq!(row["blocked"], true);
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        let text = &notifier.sent[0].1;
        assert!(text.contains("typed harness failure"), "{text}");
        assert!(text.contains("context-length"), "{text}");
        assert!(text.contains("nothing was restarted"), "{text}");
        assert!(!text.contains("Answer the prompt"), "{text}");
    }

    #[test]
    fn health_rows_name_the_dry_run_proof_bundle() {
        use crate::harness::transcript::{Activity, TurnEnd};
        let mut dead = observation(
            "coordinator",
            "idle",
            Some(include_str!("../testdata/stuck/muse-context-length.txt")),
        );
        let mut activity = Activity::default();
        activity.turn_ended(900.0, "completed");
        activity.prompt(1000.0);
        assert!(activity.turn_open, "a prompt opens the turn in production");
        dead.transcript = Some(activity);
        let row = health_row(&dead, true, 3000.0);
        assert_eq!(row["verdict"], "failure-typed");
        assert_eq!(row["proof"]["typed_error"], true);
        assert_eq!(row["proof"]["delivered_after_completed"], true);
        assert_eq!(row["proof"]["grace_elapsed"], true);
        assert_eq!(row["proof"]["recheck"], false);
        assert!(row["decision"].as_str().unwrap().contains("dry-run"));
        // No error row, but a delivered prompt and no completed turn past grace.
        dead.screen = Some("❯".to_owned());
        assert_eq!(
            health_row(&dead, true, 3000.0)["verdict"],
            "delivered-no-turn"
        );
        // A working agent with the same queue is not a finding.
        dead.status = "working".to_owned();
        assert_eq!(health_row(&dead, true, 3000.0)["verdict"], "working");
        // A stale error a completed turn answered, and a cancelled end.
        let mut stale = observation("lane", "idle", Some("❯\n"));
        stale.transcript = Some(Activity {
            prompt_at: Some(1000.0),
            turn_ends: vec![TurnEnd {
                at: 2000.0,
                outcome: "cancelled".to_owned(),
            }],
            turn_error: Some(crate::harness::transcript::TurnError {
                at: 1500.0,
                detail: "old".to_owned(),
                ..Default::default()
            }),
            ..Activity::default()
        });
        // Cancelled is an end, but the error is after the last completed turn:
        // with a completed end after it, the row is clean.
        stale.transcript.as_mut().unwrap().turn_ends.push(TurnEnd {
            at: 2500.0,
            outcome: "completed".to_owned(),
        });
        assert_ne!(
            health_row(&stale, false, 3000.0)["verdict"],
            "failure-typed"
        );
        assert_eq!(
            health_row(&observation("coordinator", "gone", None), true, 3000.0)["verdict"],
            "unreachable"
        );
        // Nothing read is unproven, never clean.
        let blank = observation("lane", "idle", None);
        assert_eq!(health_row(&blank, false, 3000.0)["verdict"], "unproven");
        assert_eq!(
            health_row(
                &observation("coordinator", "taken-over", None),
                true,
                3000.0
            )["verdict"],
            "idle-expected"
        );
        assert_eq!(
            coordinator_health_status(
                &json!({"agent_status": "taken-over", "takeover_needs_handback": true}),
                true
            ),
            "gone",
            "nothing serves a handback coordinator's queue"
        );
        assert_eq!(
            coordinator_health_status(
                &json!({"adapter": "agentcloud", "lifecycle": "stopped"}),
                false
            ),
            "gone"
        );
        assert_eq!(
            coordinator_health_status(
                &json!({"adapter": "agentcloud", "lifecycle": "running"}),
                false
            ),
            "unknown"
        );
        assert_eq!(
            coordinator_health_status(
                &json!({"adapter": "agentcloud", "lifecycle": "running",
                        "agent_status": "unknown", "probe_error": "list failed"}),
                false
            ),
            "unknown",
            "a cloud probe error is unproven, not gone"
        );
        assert_eq!(
            coordinator_health_status(
                &json!({"agent_status": "unknown", "probe_error": "pane gone"}),
                true
            ),
            "gone"
        );
        let cloud = cloud_health_row(&json!({"name":"leaf","agent_status":"idle",
            "lifecycle":"running","cloud":{"harness":"muse-code","running":false},
            "probe_error":null,"agentcloud":{"launch":{"node_id":"node-a"}}}));
        assert_eq!(cloud["verdict"], "healthy");
        assert_eq!(cloud["cloud_reporting"], "partial");
        for (life, want) in [
            ("launch_failed", "failure-typed"),
            ("adopt_failed", "failure-typed"),
            ("stopping", "unproven"),
            ("stopped", "idle-expected"),
        ] {
            assert_eq!(
                cloud_health_row(&json!({"name":"x","lifecycle":life}))["verdict"],
                want,
                "{life}"
            );
        }
        assert_eq!(
            cloud_health_row(&json!({"name":"x"}))["verdict"],
            "unproven"
        );
        assert_eq!(
            cloud_health_row(
                &json!({"name":"x","lifecycle":"running","agent_status":"working",
            "cloud":{"last_outcome":"failed"},"probe_error":null})
            )["verdict"],
            "working",
            "listing working wins over stale failed outcome"
        );
        let mut row = cloud_health_row(
            &json!({"name":"x","lifecycle":"running","probe_error":"list failed"}),
        );
        merge_cloud_turn(&mut row, &json!({"turn":"working","cause":"failed"}));
        assert_eq!(row["verdict"], "working");
        assert_eq!(row["cause"], Value::Null, "open run beats older failure");
        let cloud_row = |typed: bool, verdict: &str| {
            json!({"coordinator":true,"cloud":true,
            "verdict":verdict,"proof":{"recheck":true,"typed_error":typed}})
        };
        assert!(!turnover_eligible(&cloud_row(false, "failure-typed")));
        assert!(turnover_eligible(&cloud_row(true, "failure-typed")));
        assert!(!turnover_eligible(&cloud_row(false, "unreachable")));
        let mut first = json!({"agent":"c","status":"gone","verdict":"unreachable","proof":{}});
        merge_cloud_coordinator(
            &mut first,
            cloud_health_row(&json!({"name":"c","lifecycle":"stopped"})),
        );
        assert_eq!(
            first["verdict"], "unreachable",
            "observation lifecycle wins"
        );
        let mut taken =
            json!({"agent":"c","status":"taken-over","verdict":"idle-expected","proof":{}});
        merge_cloud_coordinator(
            &mut taken,
            cloud_health_row(
                &json!({"name":"c","lifecycle":"running","agent_status":"idle","cloud":{},"probe_error":null}),
            ),
        );
        assert_eq!(taken["verdict"], "idle-expected");
        for state in [
            "gone",
            "paused",
            "move-pending",
            "turning-over",
            "taken-over",
        ] {
            let mut first =
                json!({"agent":"c","status":state,"verdict":"idle-expected","proof":{}});
            merge_cloud_coordinator(
                &mut first,
                cloud_health_row(&json!({"name":"c","lifecycle":"launch_failed"})),
            );
            assert_eq!(first["verdict"], "idle-expected", "{state}");
        }
        let mut rows: Vec<Value> = ["a", "b", "c", "d"]
            .iter()
            .map(|n| json!({"agent":n}))
            .collect();
        let mut cursor = 0;
        tail_order(&mut rows, &mut cursor, Some("c"));
        assert_eq!(rows[0]["agent"], "c", "coordinator pinned");
        assert_eq!(cursor, 0, "cursor moves only for tails spent");
        let started = Instant::now();
        assert_eq!(
            check_deadline(started, Some(Duration::from_secs(60))),
            Some(started + Duration::from_secs(60)),
            "no reserve"
        );
        // One step per spent sweep reaches every lane.
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..4 {
            tail_order(&mut rows, &mut cursor, Some("c"));
            seen.insert(rows[1]["agent"].as_str().unwrap_or_default().to_owned());
            cursor += 1; // a tail was spent
        }
        assert!(seen.len() >= 3, "rotation coverage {seen:?}");
        let mut rows: Vec<Value> = ["a", "b", "c", "d"]
            .iter()
            .map(|n| {
                json!({
            "agent":n,"lifecycle":"running","verdict":if *n=="b" {"healthy"} else {"unproven"},
            "proof":{}})
            })
            .collect();
        let mut cursor = 0;
        let mut fetched = Vec::new();
        for _ in 0..4 {
            run_cloud_tails(
                &mut rows,
                &mut cursor,
                Some("a"),
                Instant::now() + Duration::from_secs(30),
                |n, _| {
                    fetched.push(n.to_owned());
                    Some(Ok(json!({"turn":"idle","cause":null})))
                },
            );
            for r in &mut rows {
                if r["agent"] != "b" {
                    r["verdict"] = json!("unproven");
                }
            }
        }
        assert!(
            fetched.contains(&"d".to_owned()),
            "d not starved {fetched:?}"
        );
        assert_eq!(
            rows.iter()
                .map(|r| r["agent"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["a", "b", "c", "d"]
        );
        let mut typed = json!({"agent":"c","status":"idle","verdict":"unproven","proof":{}});
        let mut failed = cloud_health_row(&json!({"name":"c","lifecycle":"launch_failed"}));
        failed["agent"] = json!("c");
        merge_cloud_coordinator(&mut typed, failed);
        assert_eq!(typed["proof"]["typed_error"], true, "proof survives merge");
        assert_eq!(
            cloud_health_row(
                &json!({"name":"x","lifecycle":"running","agent_status":"idle",
            "cloud":{"last_outcome":"failed-ish"},"probe_error":null})
            )["verdict"],
            "healthy"
        );
        assert_eq!(
            cloud_health_row(&json!({"name":"s","lifecycle":"stopped"}))["verdict"],
            "idle-expected"
        );
        assert_eq!(
            cloud_health_row(
                &json!({"name":"f","lifecycle":"running","agent_status":"failed","cloud":{},"probe_error":null})
            )["verdict"],
            "failure-typed"
        );
        assert_eq!(
            cloud_health_row(
                &json!({"name":"x","lifecycle":"running","probe_error":"list failed"})
            )["verdict"],
            "unproven"
        );
        for status in ["dead", "unreachable"] {
            assert_eq!(
                coordinator_health_status(
                    &json!({"agent_status": status, "probe_error": "wrapper gone"}),
                    true
                ),
                "gone",
                "dead headless coordinator: {status}"
            );
        }
    }

    /// A probe whose coordinator observation carries a transcript death the
    /// screen cannot see (#3100).
    struct CoordObservationProbe(Observation);
    impl Probe for CoordObservationProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            let mut monitor = observation("monitor", "idle", Some("❯\n"));
            monitor.standing = true;
            Ok(vec![monitor])
        }
        fn coordinator_observation(&mut self) -> Option<Observation> {
            Some(self.0.clone())
        }
    }

    #[test]
    fn the_hourly_sweep_notices_a_coordinator_transcript_death_once_an_hour() {
        use crate::harness::transcript::{Activity, TurnEnd, TurnError};
        let mut options = options();
        options.notice_fallback = vec!["liaison".to_owned()];
        options.health_monitor = Some("monitor".to_owned());
        options.health_turnover_profile = Some("coordinator".to_owned());
        let mut dead = observation("coordinator", "idle", Some("❯\n"));
        dead.transcript = Some(Activity {
            prompt_at: Some(1000.0),
            turn_ends: vec![TurnEnd {
                at: 900.0,
                outcome: "completed".to_owned(),
            }],
            turn_error: Some(TurnError {
                at: 1100.0,
                status: Some(400),
                kind: Some("context_length_exceeded".to_owned()),
                transient: Some(false),
                detail: "context window".to_owned(),
            }),
            ..Activity::default()
        });
        let mut probe = CoordObservationProbe(dead);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let first = watch_agents_once(&mut probe, &mut notifier, &mut state, 3000.0, &options);
        assert_eq!(first["health_sweep"]["due"], true, "{first}");
        assert_eq!(first["health_sweep"]["rows"][0]["verdict"], "failure-typed");
        assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
        assert_eq!(notifier.sent[0].0, "liaison");
        assert!(notifier.sent[0].1.contains("dry-run only"));
        assert_eq!(notifier.sent[1].0, "monitor");
        assert!(notifier.sent[1]
            .1
            .contains("Do not stop, restart, designate"));
        let second = watch_agents_once(&mut probe, &mut notifier, &mut state, 3600.0, &options);
        assert_eq!(second["health_sweep"]["due"], true, "five-minute recheck");
        assert_eq!(second["health_sweep"]["rows"][0]["proof"]["recheck"], true);
        assert_eq!(
            second["health_sweep"]["rows"][0]["transcript_status"],
            "turn-error"
        );
        assert_eq!(notifier.sent.len(), 2, "no duplicate notice or wake");
        assert_eq!(
            notifier.turnovers,
            ["coordinator:coordinator"],
            "disposable drill: one turnover, only after recheck"
        );
        assert_eq!(second["health_sweep"]["turnover"]["model"], "live-model");
        let third = watch_agents_once(&mut probe, &mut notifier, &mut state, 7200.0, &options);
        assert_eq!(third["health_sweep"]["due"], true);
        assert_eq!(
            notifier
                .sent
                .iter()
                .filter(|(to, _, _)| to == "monitor")
                .count(),
            1,
            "one wake per fingerprint per six hours"
        );
        // Check-only moves no sweep state.
        let mut state = WatchState::default();
        let mut check = options.clone();
        check.check_only = true;
        let mut notifier = RecordingNotifier::default();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 3000.0, &check);
        assert!(state.health_sweep_at.is_none() && notifier.sent.is_empty());
        // A failing wake retries in five minutes without re-sending the
        // notice that succeeded beside it.
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier {
            fail_containing: vec!["health monitor".to_owned()],
            ..Default::default()
        };
        watch_agents_once(&mut probe, &mut notifier, &mut state, 3000.0, &options);
        let notices = notifier
            .sent
            .iter()
            .filter(|(to, _, _)| to == "liaison")
            .count();
        assert_eq!(notices, 1, "{:?}", notifier.sent);
        let early = watch_agents_once(&mut probe, &mut notifier, &mut state, 3100.0, &options);
        assert_eq!(early["health_sweep"]["due"], false, "bounded retry");
        let retry = watch_agents_once(&mut probe, &mut notifier, &mut state, 3300.0, &options);
        assert_eq!(retry["health_sweep"]["due"], true);
        assert_eq!(
            notifier
                .sent
                .iter()
                .filter(|(to, _, _)| to == "liaison")
                .count(),
            1,
            "successful notice not re-sent on wake retry"
        );
    }

    struct HealthSweepProbe {
        coordinator: Observation,
        lanes: Vec<Observation>,
    }
    impl Probe for HealthSweepProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(self.lanes.clone())
        }
        fn coordinator_observation(&mut self) -> Option<Observation> {
            Some(self.coordinator.clone())
        }
    }

    #[test]
    fn a_healthy_sweep_is_silent_and_two_dead_lanes_wake_the_monitor() {
        use crate::harness::transcript::{Activity, TurnEnd};
        let mut options = options();
        options.health_monitor = Some("monitor".to_owned());
        let mut coordinator = observation("coordinator", "idle", Some("❯\n"));
        coordinator.transcript = Some(Activity {
            turn_ends: vec![TurnEnd {
                at: 900.0,
                outcome: "completed".to_owned(),
            }],
            ..Activity::default()
        });
        let mut lane = observation("lane-a", "idle", Some("❯\n"));
        lane.standing = true;
        let mut probe = HealthSweepProbe {
            coordinator: coordinator.clone(),
            lanes: vec![lane],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 3000.0, &options);
        assert_eq!(report["health_sweep"]["findings"], 0, "{report}");
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);

        let dead = include_str!("../testdata/stuck/muse-provider-chain.txt");
        let mut probe = HealthSweepProbe {
            coordinator: coordinator.clone(),
            lanes: vec![
                observation("lane-a", "idle", Some(dead)),
                observation("lane-b", "idle", Some(dead)),
                {
                    let mut monitor = observation("monitor", "idle", Some("❯\n"));
                    monitor.standing = true;
                    monitor
                },
            ],
        };
        let mut state = WatchState::default();
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 3000.0, &options);
        assert_eq!(report["health_sweep"]["findings"], 2, "{report}");
        let wakes: Vec<_> = notifier
            .sent
            .iter()
            .filter(|(to, _, _)| to == "monitor")
            .collect();
        assert_eq!(wakes.len(), 1, "{:?}", notifier.sent);
        // An absent or itself-dead monitor is never woken (#3100).
        for monitor in ["nobody", "lane-a"] {
            let mut options = options.clone();
            options.health_monitor = Some(monitor.to_owned());
            let mut probe = HealthSweepProbe {
                coordinator: coordinator.clone(),
                lanes: vec![
                    observation("lane-a", "idle", Some(dead)),
                    observation("lane-b", "idle", Some(dead)),
                ],
            };
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 3000.0, &options);
            assert_eq!(
                report["health_sweep"]["monitor_wake"],
                Value::Null,
                "{monitor}"
            );
            assert!(state.health_wakes.is_empty(), "{monitor}");
        }
    }

    #[test]
    fn a_blocked_coordinator_with_no_fallback_raises_the_owner_alarm() {
        let mut probe = CoordScreenProbe(vec![Some(QUESTION_SCREEN.to_owned())]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let options = options();
        let row =
            report_coordinator_blocked(&mut probe, &mut notifier, &mut state, 1000.0, &options)
                .expect("a blocked row");
        assert_eq!(row["blocked"], true);
        assert!(notifier.sent.is_empty(), "nothing queued to any agent");
        assert_eq!(notifier.alarms.len(), 1);
        assert!(
            notifier.alarms[0].1.contains("swap file"),
            "{}",
            notifier.alarms[0].1
        );
    }

    /// #2817: the watcher owner alarm posts through the bridge in the
    /// bridge's voice: the `[agentctl chat bridge]` tag, ERROR level, and
    /// an italic body, keeping its watch-agents origin in the text.
    #[test]
    fn the_watcher_owner_alarm_posts_with_the_bridge_tag() {
        let fixture =
            std::env::temp_dir().join(format!("agentctl-watch-alarm-tag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fixture);
        std::fs::create_dir_all(&fixture).expect("fixture");
        std::fs::set_permissions(
            &fixture,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("private fixture");
        let helper = fixture.join("helper");
        std::fs::copy(
            std::fs::canonicalize("/bin/sh").expect("canonical shell"),
            &helper,
        )
        .expect("copy native helper");
        std::fs::set_permissions(&helper, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .expect("private helper");
        let record = fixture.join("wire.txt");
        let script = format!(
            "IFS= read -r request || exit 2; printf '%s' \"$request\" > {}; id=$(printf '%s' \"$request\" | sed -n 's/.*\"id\":\"\\([^\"]*\\)\".*/\\1/p'); printf '{{\"version\":1,\"id\":\"%s\",\"action\":\"send\",\"ok\":true,\"receipt\":{{\"message_id\":\"spaces/example/messages/alarm\"}}}}\\n' \"$id\"",
            record.display()
        );
        let root = fixture.join("state");
        crate::chat_runtime::BridgeState::initialize(
            &root,
            crate::chat_runtime::BridgeConfiguration {
                slack_workspace_url: None,
                issue_url_template: None,
                unknown: Default::default(),
                subscription_plugin: "fixture".to_owned(),
                subscription_environment: Vec::new(),
                channel_ids: vec!["spaces/example".to_owned()],
                allowed_senders: vec!["users/owner".to_owned()],
                max_grant_seconds: crate::chat_runtime::DEFAULT_MAX_GRANT_SECONDS,
                agent_name: "coordinator".to_owned(),
                agent_label: "coordinator".to_owned(),
                outbound_enabled: true,
                ack_reaction: crate::chat_runtime::ReactionSetting::Disabled,
                receipt_reaction: crate::chat_runtime::ReactionSetting::Inherit,
                delivery_latency_reaction: Some(false),
                delivery_latency_test_override: false,
                reject_reaction: crate::chat_runtime::ReactionSetting::Inherit,
                backend_configuration: None,
                outbound_command: Some(crate::chat_runtime::OutboundCommandConfiguration {
                    unknown: Default::default(),
                    executable: helper,
                    arguments: vec!["-c".to_owned(), script],
                    environment: Vec::new(),
                    timeout_millis: 2_000,
                    shutdown_grace_millis: 50,
                }),
                reply_alias_range: None,
                slack_format: None,
                slack_format_by_channel: std::collections::BTreeMap::new(),
                long_markdown_route: false,
                relay_channels: Vec::new(),
                labels: None,
                reply_windows: None,
                command_only_replies: false,
            },
        )
        .expect("initialize bridge state");
        // #3060: one private event sink, so the queued bytes can be
        // read back through this real caller.
        for (name, text) in [
            ("sink.token", "token-1\n"),
            (
                crate::chat_event_sink::SINKS_FILE,
                r#"{"version": 1, "sender": {"id": "U0BRIDGE01"}, "sinks": [{"name": "reader",
                    "url": "https://reader.example/tail", "token_file": "sink.token",
                    "kinds": ["message.posted"]}]}"#,
            ),
        ] {
            let path = root.join(name);
            std::fs::write(&path, text).expect("sink file");
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .expect("private sink file");
        }
        let client = crate::client::HerdrClient::with_executable(
            "direct",
            std::path::Path::new("/missing/herdr"),
        )
        .expect("construct client");
        let mut notifier = ManagedNotifier::new(&client, &fixture.join("registry"))
            .with_owner_alarm_bridge(Some(root.clone()));
        let outcome = notifier
            .owner_alarm("[agentctl daemon] jammed", "alarm-1")
            .expect("owner alarm posts");
        assert!(
            outcome.contains("spaces/example/messages/alarm"),
            "{outcome}"
        );
        let wire = std::fs::read_to_string(&record).expect("wire record");
        let frame: serde_json::Value = serde_json::from_str(&wire).expect("wire frame");
        assert_eq!(
            frame["text"].as_str().expect("wire text"),
            "[agentctl chat bridge] ERROR: _daemon: jammed_"
        );
        let queued: Vec<serde_json::Value> = std::fs::read_dir(
            root.join(crate::chat_event_sink::SINKS_DIRECTORY)
                .join("reader")
                .join("queue"),
        )
        .expect("sink queue")
        .map(|entry| {
            serde_json::from_slice(
                &std::fs::read(entry.expect("queued record").path()).expect("queued bytes"),
            )
            .expect("queued JSON")
        })
        .collect();
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(
            queued[0]["author"],
            serde_json::json!({"kind": "bridge", "origin": "watcher_alarm",
                               "agent": null, "generation": null})
        );
        assert_eq!(queued[0]["binding_id"], serde_json::Value::Null);
        let _ = std::fs::remove_dir_all(&fixture);
    }

    /// #731 agentctl-paste-tail-flush sweep fixture: one agent whose editor
    /// holds a draft, and one queue proving what agentctl typed.
    struct SweepProbe {
        queue: PathBuf,
        screens: Vec<(String, String, String)>,
    }

    impl Probe for SweepProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn editor_screens(&mut self) -> Vec<(String, String, String)> {
            self.screens.clone()
        }
        fn agent_queue(&self, _agent: &str) -> Option<PathBuf> {
            Some(self.queue.clone())
        }
    }

    fn sweep_queue(tag: &str, typed_at: f64) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        let queue =
            std::env::temp_dir().join(format!("agentctl-sweep-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&queue);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(queue.join("processed"))
            .unwrap();
        let prompt = "[from lane-a via agentctl · reply: agentctl send lane-a]\nfirst line of the message\nsecond line follows here\nafter. Needs your disposition (ledger-tree file). Details in the queue.";
        crate::agent::atomic_json(
            &queue.join("processed/lane.json"),
            &json!({"id": "lane", "text": prompt, "delivery_state": "processed",
                    "inflight_at": typed_at}),
        )
        .unwrap();
        queue
    }

    fn sweep_screen(draft: &str) -> String {
        let screen = crate::submission::fake::FakeScreen::new("claude", false);
        screen.leave_draft(draft);
        screen.render()
    }

    const SWEEP_TAIL: &str =
        "after. Needs your disposition (ledger-tree file). Details in the queue.";

    #[test]
    fn an_idle_sweep_flushes_our_old_tail_and_notices_the_coordinator() {
        let queue = sweep_queue("old", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), sweep_screen(SWEEP_TAIL), "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            1_120.0,
            &options(),
        );
        assert_eq!(rows[0]["action"], "flushed", "{rows:?}");
        assert_eq!(notifier.flushes, ["worker"]);
        assert!(
            notifier
                .urgent
                .iter()
                .any(|id| id == "draft-swept:worker:lane"),
            "{:?}",
            notifier.urgent
        );
        assert!(state.draft_sweeps.is_empty());
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn an_idle_sweep_waits_for_a_fresh_tail_and_never_touches_foreign_text() {
        let queue = sweep_queue("fresh", 1_100.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), sweep_screen(SWEEP_TAIL), "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            1_120.0,
            &options(),
        );
        assert_eq!(rows[0]["action"], "waiting", "{rows:?}");
        assert!(notifier.flushes.is_empty());
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_foreign_draft_is_left_alone_and_reported_with_its_age() {
        // #808: text agentctl cannot attribute may be a person's, so it is
        // never flushed — but it blocks every delivery to the pane, so the
        // watcher reports it with its first line and how long it has blocked.
        let queue = sweep_queue("foreign", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![(
                "worker".into(),
                sweep_screen("a person's own half-written note"),
                "claude".into(),
            )],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            5_000.0,
            &options(),
        );
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["draft"], "unattributed", "{rows:?}");
        assert_eq!(rows[0]["first_line"], "a person's own half-written note");
        assert_eq!(rows[0]["age_seconds"], 0.0, "{rows:?}");
        assert!(notifier.flushes.is_empty(), "never flushed");
        // Two minutes on, the same draft is older, and the coordinator is
        // told once.
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            5_120.0,
            &options(),
        );
        assert_eq!(rows[0]["age_seconds"], 120.0, "{rows:?}");
        let notices: Vec<&String> = notifier
            .urgent
            .iter()
            .filter(|id| id.starts_with("draft-unattributed:worker:"))
            .collect();
        assert_eq!(notices.len(), 1, "{:?}", notifier.urgent);
        assert!(notifier.flushes.is_empty());
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_flush_that_fails_twice_is_reported_blocked_once() {
        let queue = sweep_queue("blocked", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), sweep_screen(SWEEP_TAIL), "claude".into())],
        };
        let mut notifier = RecordingNotifier {
            flush_fails: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        for now in [1_120.0, 1_180.0, 1_240.0] {
            let screens = probe.screens.clone();
            sweep_editor_drafts(
                &mut probe,
                &mut notifier,
                &mut state,
                screens,
                now,
                &options(),
            );
        }
        assert_eq!(notifier.flushes.len(), 3);
        let blocked: Vec<&String> = notifier
            .urgent
            .iter()
            .filter(|id| id.starts_with("draft-sweep-blocked:"))
            .collect();
        assert_eq!(blocked.len(), 1, "{:?}", notifier.urgent);
        let _ = std::fs::remove_dir_all(&queue);
    }

    // #1546 agentctl-unsubmitted-paste-backstop: sanitised captures of the
    // busy layouts that left pastes unsubmitted on 2026-11-14 (names, paths
    // and text replaced; layout kept). A Muse pane at work draws its
    // terminals panel between the editor's bottom rule and the footer.
    fn sweep_muse_screen(draft: &str) -> String {
        let divider = "─".repeat(40);
        let footer = "main · ↓ to select\n├ ◆ Watch a gate  watching  1h 00m 00s\n└ +2\n  model-x · xhigh · ~/work/proj · YOLO";
        let body: Vec<String> = draft.lines().map(str::to_owned).collect();
        let mut editor = vec![format!("❯ {}", body[0])];
        editor.extend(body[1..].iter().map(|line| format!("  {line}")));
        format!(
            "◆ earlier work\n{divider}\n{}\n{divider}\n{footer}\n",
            editor.join("\n")
        )
    }

    const SWEEP_PROMPT: &str = "[from lane-a via agentctl · reply: agentctl send lane-a]\nfirst line of the message\nsecond line follows here\nafter. Needs your disposition (ledger-tree file). Details in the queue.";

    #[test]
    fn a_muse_draft_under_a_background_panel_is_flushed_by_the_sweep() {
        let queue = sweep_queue("muse", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![(
                "worker".into(),
                sweep_muse_screen(SWEEP_PROMPT),
                "muse".into(),
            )],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            1_120.0,
            &options(),
        );
        assert_eq!(rows[0]["action"], "flushed", "{rows:?}");
        assert_eq!(notifier.flushes, ["worker"]);
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_muse_placeholder_unique_to_an_older_delivery_is_flushed_by_the_sweep() {
        // #1732: the stuck paste is no longer the lane's latest delivery, but
        // its placeholder size is unique among the typed records, so the
        // sweep attributes and flushes it instead of calling it foreign.
        use std::os::unix::fs::DirBuilderExt;
        let queue =
            std::env::temp_dir().join(format!("agentctl-sweep-muse-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&queue);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(queue.join("processed"))
            .unwrap();
        let older = "[from lane-a via agentctl · reply: agentctl send lane-a]\na longer older message that Muse collapsed to a placeholder for the editor";
        let newer = "[from lane-a via agentctl · reply: agentctl send lane-a]\nshort";
        for (id, text, at) in [("older", older, 1_000.0), ("newer", newer, 1_050.0)] {
            crate::agent::atomic_json(
                &queue.join(format!("processed/{id}.json")),
                &json!({"id": id, "text": text, "delivery_state": "processed",
                        "inflight_at": at}),
            )
            .unwrap();
        }
        let shown = crate::client::muse_paste_length(older);
        let screen = sweep_muse_screen(&format!("[Pasted Content {shown} chars]"));
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), screen, "muse".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            1_120.0,
            &options(),
        );
        assert_eq!(rows[0]["action"], "flushed", "{rows:?}");
        assert_eq!(rows[0]["id"], "older", "{rows:?}");
        assert_eq!(notifier.flushes, ["worker"]);
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_claude_tall_draft_with_no_top_rule_is_flushed_by_the_sweep() {
        // A long pasted draft grows the composer upward until its top rule
        // leaves the visible frame; only the bottom rule, under a footer
        // counting background agents, remains.
        let divider = "─".repeat(40);
        let screen = format!(
            "● earlier output\n❯ {SWEEP_TAIL}\n{divider}\n  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt · ← 2 agents\n"
        );
        let queue = sweep_queue("tall", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), screen, "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            1_120.0,
            &options(),
        );
        assert_eq!(rows[0]["action"], "flushed", "{rows:?}");
        assert_eq!(notifier.flushes, ["worker"]);
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_delivered_claude_draft_is_reported_not_flush_attempted() {
        // The sweep must call a draft ours only under the vouching the
        // flush itself applies (Unproven for Claude): a whole prompt the
        // queue records as delivered may be a person's history recall.
        // A short prompt, so the fake screen draws its text, not a
        // numbered paste placeholder (which vouches by its label).
        use std::os::unix::fs::DirBuilderExt;
        let queue =
            std::env::temp_dir().join(format!("agentctl-sweep-delivered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&queue);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(queue.join("processed"))
            .unwrap();
        let short = "[from lane-a via agentctl · reply: agentctl send lane-a]\na short delivered prompt that stayed whole";
        crate::agent::atomic_json(
            &queue.join("processed/lane.json"),
            &json!({"id": "lane", "text": short, "delivery_state": "processed",
                    "inflight_at": 1_000.0}),
        )
        .unwrap();
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), sweep_screen(short), "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            1_120.0,
            &options(),
        );
        assert_eq!(rows[0]["draft"], "unattributed", "{rows:?}");
        assert!(notifier.flushes.is_empty(), "{:?}", notifier.flushes);
        let _ = std::fs::remove_dir_all(&queue);
    }

    // #1560 harness-agnostic-stuck-paste-backstop: fake-pane fixtures for
    // the general path. Screens are plain text shapes per TUI; the queue
    // (sweep_queue) proves what agentctl delivered. Polls are driven by
    // fake `now` values, never by sleeping.
    fn backstop_screen(harness: &str, prompt: &str) -> String {
        let divider = "─".repeat(40);
        match harness {
            "claude" => {
                let mut lines = vec!["● earlier work".to_owned(), divider.clone()];
                for (index, line) in prompt.lines().enumerate() {
                    lines.push(if index == 0 {
                        format!("❯ {line}")
                    } else {
                        format!("  {line}")
                    });
                }
                lines.push(divider);
                lines.push("  model-x · context left".to_owned());
                lines.join("\n")
            }
            "codex" => {
                let mut lines = vec!["• earlier work".to_owned()];
                for (index, line) in prompt.lines().enumerate() {
                    lines.push(if index == 0 {
                        format!("› {line}")
                    } else {
                        format!("  {line}")
                    });
                }
                lines.push("  GPT · /work · ← for agents".to_owned());
                lines.join("\n")
            }
            "muse" => sweep_muse_screen(prompt),
            _ => {
                let mut lines = vec!["??? some other TUI".to_owned()];
                for (index, line) in prompt.lines().enumerate() {
                    lines.push(if index == 0 {
                        format!("> {line}")
                    } else {
                        line.to_owned()
                    });
                }
                lines.push("[type a message, Enter to send]".to_owned());
                lines.join("\n")
            }
        }
    }

    fn run_backstop(
        probe: &mut SweepProbe,
        notifier: &mut RecordingNotifier,
        state: &mut WatchState,
        screens: Vec<(String, String, String)>,
        nows: &[f64],
    ) -> Vec<Value> {
        let mut rows = Vec::new();
        for now in nows {
            rows = sweep_paste_backstop(
                probe,
                notifier,
                state,
                screens.clone(),
                &BTreeSet::new(),
                *now,
                &options(),
            );
        }
        rows
    }

    #[test]
    fn a_stuck_paste_is_pressed_then_consumed_on_every_tui_shape() {
        for harness in ["claude", "codex", "muse", "unknown-tui"] {
            let queue = sweep_queue(&format!("backstop-{harness}"), 1_000.0);
            let stuck = backstop_screen(harness, SWEEP_PROMPT);
            let mut probe = SweepProbe {
                queue: queue.clone(),
                screens: vec![("worker".into(), stuck.clone(), harness.into())],
            };
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            let screens = vec![("worker".to_owned(), stuck, harness.to_owned())];
            // Three static polls spanning over 45 s: one press, noticed.
            let rows = run_backstop(
                &mut probe,
                &mut notifier,
                &mut state,
                screens,
                &[1_120.0, 1_180.0, 1_240.0],
            );
            assert_eq!(rows[0]["backstop"], "pressed", "{harness}: {rows:?}");
            assert_eq!(notifier.presses, ["worker"], "{harness}");
            assert!(
                notifier
                    .urgent
                    .iter()
                    .any(|id| id == "gen-backstop:worker:lane:1"),
                "{harness}: {:?}",
                notifier.urgent
            );
            // The prompt is consumed: its text leaves the lower region and
            // the remembered prompt clears with no further press.
            let cleared =
                "◆ earlier work\n────────────────\n❯ \n────────────────\n  model-x · context left\n"
                    .to_owned();
            let screens = vec![("worker".to_owned(), cleared, harness.to_owned())];
            let rows = run_backstop(&mut probe, &mut notifier, &mut state, screens, &[1_300.0]);
            assert_eq!(rows[0]["backstop"], "consumed", "{harness}: {rows:?}");
            assert_eq!(rows[0]["recovered"], true, "{harness}: {rows:?}");
            assert_eq!(notifier.presses.len(), 1, "{harness}");
            assert!(state.general_backstop.is_empty(), "{harness}");
            // The rescue stamps its own record (#3441), so an
            // unconfirmed stranded prompt doesn't stay a candidate
            // after the backstop itself submitted it.
            let record =
                crate::agent::read_private_json(&queue.join("processed/lane.json")).unwrap();
            assert!(
                record["draft_recovered_at"].is_number(),
                "{harness}: {record}"
            );
            let _ = std::fs::remove_dir_all(&queue);
        }
    }

    #[test]
    fn a_rescue_is_stamped_before_a_newer_prompt_takes_the_screen() {
        // #3441, the live shape: prompts wait behind the stuck one, so
        // the pass after the press shows a newer prompt matching the
        // bottom instead of an empty screen. The old entry is disposed
        // of on its own evidence first, or the new match would replace
        // it and the rescued record would never earn its stamp. A blank
        // mid-redraw screen in between isn't that evidence.
        let queue = sweep_queue("backstop-two", 1_000.0);
        let newer = "[from lane-b via agentctl · reply: agentctl send lane-b]\nthe queue behind the rescue drains at once\nand this newer prompt takes the bottom rows\nwith its own unrelated ending here.";
        crate::agent::atomic_json(
            &queue.join("processed/newer.json"),
            &json!({"id": "newer", "text": newer, "delivery_state": "processed",
                    "inflight_at": 1_100.0}),
        )
        .unwrap();
        let stuck = backstop_screen("claude", SWEEP_PROMPT);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), stuck.clone(), "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = vec![("worker".to_owned(), stuck, "claude".to_owned())];
        let rows = run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[1_120.0, 1_180.0, 1_240.0],
        );
        assert_eq!(rows[0]["backstop"], "pressed", "{rows:?}");
        assert_eq!(rows[0]["id"], "lane", "{rows:?}");
        // Blank isn't evidence: the entry stands and nothing is stamped.
        let screens = vec![(
            "worker".to_owned(),
            "  \n\n".to_owned(),
            "claude".to_owned(),
        )];
        let rows = run_backstop(&mut probe, &mut notifier, &mut state, screens, &[1_270.0]);
        assert_eq!(rows[0]["backstop"], "held-blank", "{rows:?}");
        assert!(state.general_backstop.contains_key("worker"));
        let record = crate::agent::read_private_json(&queue.join("processed/lane.json")).unwrap();
        assert!(record.get("draft_recovered_at").is_none(), "{record}");
        // The newer prompt takes the screen: the rescue is stamped and
        // cleared first, then the new match starts its own poll run.
        let screens = vec![(
            "worker".to_owned(),
            backstop_screen("claude", newer),
            "claude".to_owned(),
        )];
        let rows = run_backstop(&mut probe, &mut notifier, &mut state, screens, &[1_300.0]);
        assert_eq!(rows[0]["backstop"], "consumed", "{rows:?}");
        assert_eq!(rows[0]["id"], "lane", "{rows:?}");
        assert_eq!(rows[0]["recovered"], true, "{rows:?}");
        assert_eq!(rows[1]["id"], "newer", "{rows:?}");
        let record = crate::agent::read_private_json(&queue.join("processed/lane.json")).unwrap();
        assert!(record["draft_recovered_at"].is_number(), "{record}");
        assert_eq!(state.general_backstop["worker"].prompt_id, "newer");
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_tail_only_narrow_stuck_paste_is_pressed() {
        // #1897: in a ~42-column pane the prompt's head has scrolled off;
        // only its tail shows above the composer's rule. The backstop
        // still recognises its own delivered prompt and presses Enter.
        let queue = sweep_queue("backstop-narrow", 1_000.0);
        let divider = "─".repeat(42);
        let stuck = format!(
            "● earlier work\n  second line follows\n  here after. Needs your disposition\n  (ledger-tree file). Details in the queue.\n{divider}\n  model-x · context left"
        );
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), stuck.clone(), "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = vec![("worker".to_owned(), stuck, "claude".to_owned())];
        let rows = run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[1_120.0, 1_180.0, 1_240.0],
        );
        assert_eq!(rows[0]["backstop"], "pressed", "{rows:?}");
        assert_eq!(notifier.presses, ["worker"]);
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn a_normal_submit_and_foreign_text_are_never_pressed() {
        let queue = sweep_queue("backstop-normal", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: Vec::new(),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        // Seen once, then gone (a normal submit): no press, no residue.
        let stuck = backstop_screen("claude", SWEEP_PROMPT);
        let screens = vec![("worker".to_owned(), stuck, "claude".to_owned())];
        run_backstop(&mut probe, &mut notifier, &mut state, screens, &[1_120.0]);
        let cleared =
            "◆ earlier work\n────────────────\n❯ \n────────────────\n  model-x · context left\n"
                .to_owned();
        let screens = vec![("worker".to_owned(), cleared, "claude".to_owned())];
        run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[1_180.0, 1_240.0, 1_300.0],
        );
        assert!(notifier.presses.is_empty());
        assert!(state.general_backstop.is_empty());
        // Leaving without a press proved nothing, so no recovery stamp.
        let record = crate::agent::read_private_json(&queue.join("processed/lane.json")).unwrap();
        assert!(record.get("draft_recovered_at").is_none(), "{record}");
        // Someone else's text at the bottom, however long it sits: the
        // match set is only what agentctl delivered, so no press.
        let foreign =
            "● work\n─\n❯ a person's own half-written note\n  that agentctl never sent\n─\n";
        let screens = vec![("worker".to_owned(), foreign.to_owned(), "claude".to_owned())];
        run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[1_400.0, 1_460.0, 1_520.0, 1_580.0],
        );
        assert!(notifier.presses.is_empty());
        assert!(state.general_backstop.is_empty());
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn an_approval_prompt_on_screen_means_no_press() {
        let queue = sweep_queue("backstop-approval", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: Vec::new(),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut screen = backstop_screen("claude", SWEEP_PROMPT);
        screen.push_str("Do you want to proceed?\n❯ 1. Yes\n  2. No\n");
        let screens = vec![("worker".to_owned(), screen, "claude".to_owned())];
        let rows = run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[1_120.0, 1_180.0, 1_240.0, 1_300.0],
        );
        assert_eq!(rows[0]["backstop"], "held-approval", "{rows:?}");
        assert!(notifier.presses.is_empty());
        assert!(
            notifier
                .urgent
                .iter()
                .any(|id| id == "gen-backstop-held:worker:lane"),
            "{:?}",
            notifier.urgent
        );
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn the_press_cap_is_reached_then_blocked_is_reported_once() {
        let queue = sweep_queue("backstop-cap", 1_000.0);
        let stuck = backstop_screen("unknown-tui", SWEEP_PROMPT);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), stuck.clone(), "unknown-tui".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = vec![("worker".to_owned(), stuck, "unknown-tui".to_owned())];
        // Three presses, each needing a fresh run of three static polls.
        let mut nows: Vec<f64> = Vec::new();
        let mut at = 1_120.0;
        for _ in 0..3 {
            nows.extend([at, at + 60.0, at + 120.0]);
            at += 180.0;
        }
        run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens.clone(),
            &nows,
        );
        assert_eq!(notifier.presses.len(), 3, "{:?}", notifier.presses);
        // Still stuck after the cap: one BLOCKED notice, no more presses.
        let rows = run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[at, at + 60.0],
        );
        assert_eq!(rows[0]["backstop"], "blocked", "{rows:?}");
        assert_eq!(notifier.presses.len(), 3);
        let blocked: Vec<&String> = notifier
            .urgent
            .iter()
            .filter(|id| id.starts_with("gen-backstop-blocked:"))
            .collect();
        assert_eq!(blocked.len(), 1, "{:?}", notifier.urgent);
        let _ = std::fs::remove_dir_all(&queue);
    }

    #[test]
    fn an_echoed_prompt_on_a_working_pane_is_never_pressed() {
        // Submitted and working: our prompt is echoed in the transcript,
        // the agent's output follows it, and the spinner changes each poll.
        let queue = sweep_queue("backstop-echo", 1_000.0);
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: Vec::new(),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for (index, now) in [1_120.0, 1_180.0, 1_240.0, 1_300.0].into_iter().enumerate() {
            let spinner = ["⠋", "⠙", "⠹", "⠸"][index % 4];
            let screen = format!(
                "❯ {SWEEP_PROMPT}\n● Working on the ledger now.\n  Reading the queue file.\n  Checking each entry in turn.\n{spinner} working · esc to interrupt\n"
            );
            let screens = vec![("worker".to_owned(), screen, "claude".to_owned())];
            run_backstop(&mut probe, &mut notifier, &mut state, screens, &[now]);
        }
        assert!(notifier.presses.is_empty(), "{:?}", notifier.presses);
        assert!(
            !notifier
                .urgent
                .iter()
                .any(|id| id.starts_with("gen-backstop-blocked:")),
            "{:?}",
            notifier.urgent
        );
        // Echoed with finished output on an idle pane: no press either.
        let screen = format!(
            "❯ {SWEEP_PROMPT}\n● I read the ledger and filed the disposition.\n  The queue now holds two items.\n  Both are ready for review.\n  Nothing else is pending.\n  Closing the turn now.\n"
        );
        let screens = vec![("worker".to_owned(), screen, "claude".to_owned())];
        run_backstop(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            &[1_400.0, 1_460.0, 1_520.0, 1_580.0],
        );
        assert!(notifier.presses.is_empty());
        let _ = std::fs::remove_dir_all(&queue);
    }

    fn sweep_queue_stranded(tag: &str) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        let queue =
            std::env::temp_dir().join(format!("agentctl-sweep-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&queue);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(queue.join("inbox"))
            .unwrap();
        crate::agent::atomic_json(
            &queue.join("inbox/lane.json"),
            &json!({"id": "lane", "text": SWEEP_PROMPT, "stranded_at": 1_000.0}),
        )
        .unwrap();
        queue
    }

    #[test]
    fn an_unreadable_pane_with_a_stranded_prompt_is_a_finding_not_silence() {
        let queue = sweep_queue_stranded("unreadable");
        let screen = "a menu is open\n  Yes, proceed\n  No, stop\n".to_owned();
        let mut probe = SweepProbe {
            queue: queue.clone(),
            screens: vec![("worker".into(), screen, "claude".into())],
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            5_000.0,
            &options(),
        );
        assert_eq!(rows[0]["draft"], "unreadable", "{rows:?}");
        assert!(notifier.flushes.is_empty());
        let screens = probe.screens.clone();
        let rows = sweep_editor_drafts(
            &mut probe,
            &mut notifier,
            &mut state,
            screens,
            5_120.0,
            &options(),
        );
        assert_eq!(rows[0]["draft"], "unreadable", "{rows:?}");
        let notices: Vec<&String> = notifier
            .urgent
            .iter()
            .filter(|id| id.starts_with("draft-unreadable:worker:"))
            .collect();
        assert_eq!(notices.len(), 1, "{:?}", notifier.urgent);
        let _ = std::fs::remove_dir_all(&queue);
    }

    const PROMPT_SCREEN: &str = "◆ some earlier work\nWould you like to run the following command?\n  $ make validate\n❯ Yes\n  No\n";
    const IDLE_SCREEN: &str = "◆ finished the thing\n❯\n";
    const DONE_SCREEN: &str = "◆ finished the thing\nDONE: the thing is complete\n❯\n";

    #[test]
    fn an_approval_prompt_is_reported_once_per_episode() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "working", Some("◆ running again\n"))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let first = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert_eq!(first["episodes"][0]["reported"], false, "{first}");
        assert!(notifier.sent.is_empty());
        pass(&mut probe, &mut notifier, &mut state, 299.0, &options);
        assert!(
            notifier.sent.is_empty(),
            "below the threshold nothing is sent"
        );
        let due = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(due["notice"]["notices"], 1, "{due}");
        assert_eq!(notifier.sent.len(), 1);
        assert!(
            notifier.sent[0].1.contains("worker"),
            "{}",
            notifier.sent[0].1
        );
        assert!(
            notifier.sent[0].1.contains("Would you like to run"),
            "{}",
            notifier.sent[0].1
        );
        assert_eq!(
            notifier.sent[0].0, "coordinator",
            "only the coordinator is typed into"
        );
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 420.0, &options);
        assert_eq!(
            notifier.sent.len(),
            1,
            "a fresh prompt below its threshold sends nothing"
        );
        pass(&mut probe, &mut notifier, &mut state, 720.0, &options);
        assert_eq!(
            notifier.sent.len(),
            2,
            "a cleared episode can be reported again"
        );
    }

    #[test]
    fn notices_go_to_each_agents_manager_in_one_batch_per_recipient() {
        let mut options = options();
        options.min_notice_interval = Duration::from_secs(600);
        let managed = |name: &str, recipient: Option<&str>| Observation {
            recipient: recipient.map(str::to_owned),
            ..observation(name, "idle", Some(PROMPT_SCREEN))
        };
        let round = || {
            vec![
                managed("worker-a", Some("lieutenant")),
                managed("worker-b", Some("lieutenant")),
                // At work, so it can act on its workers' notices.
                observation("lieutenant", "working", Some("◆ dispatching the workers\n")),
                // A recipient that names the coordinator is the coordinator's batch.
                managed("loner", Some("coordinator")),
            ]
        };
        let mut probe = ScriptedProbe(vec![round(), round(), round()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let due = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.sent.len(), 2, "{due}");
        let to: BTreeMap<&str, &str> = notifier
            .sent
            .iter()
            .map(|(recipient, text, _)| (recipient.as_str(), text.as_str()))
            .collect();
        assert!(to["lieutenant"].contains("worker-a") && to["lieutenant"].contains("worker-b"));
        assert!(!to["lieutenant"].contains("loner"));
        assert!(to["coordinator"].contains("loner") && !to["coordinator"].contains("worker-"));
        assert_ne!(notifier.sent[0].2, notifier.sent[1].2, "distinct batch IDs");
        assert_eq!(due["notice"]["more"][0]["sent"], true, "{due}");
        assert_eq!(state.last_notice_by.get("lieutenant"), Some(&300.0));
        assert_eq!(state.last_notice_at, Some(300.0));
        // A batch for one recipient never carries another's notices, even after a restart.
        let saved: WatchState =
            serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert_eq!(saved.last_notice_by, state.last_notice_by);
    }

    #[test]
    fn a_manager_that_cannot_take_its_batch_does_not_hold_the_notices() {
        let options = options();
        let managed = Observation {
            recipient: Some("lieutenant".to_owned()),
            ..observation("worker", "idle", Some(PROMPT_SCREEN))
        };
        let mut probe = ScriptedProbe(vec![
            vec![managed.clone()],
            vec![managed.clone()],
            vec![managed],
        ]);
        let mut notifier = RecordingNotifier {
            fail_attempts: 1,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let due = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.attempts.len(), 2, "{due}");
        assert_eq!(notifier.sent.len(), 1, "{due}");
        assert_eq!(
            notifier.sent[0].0, "coordinator",
            "the coordinator heard instead"
        );
        assert!(state.batches.is_empty() && state.pending.is_empty());
        assert_eq!(due["notice"]["redirected"], true, "{due}");
        // The redirected notice stays with the coordinator; nothing is resent to anyone.
        pass(&mut probe, &mut notifier, &mut state, 400.0, &options);
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn a_working_agent_with_changing_output_is_never_reported() {
        let options = options();
        let mut probe = ScriptedProbe(
            (0..10)
                .map(|index| {
                    vec![observation(
                        "worker",
                        "working",
                        Some(&format!("◆ step {index} of the build\n")),
                    )]
                })
                .collect(),
        );
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for step in 0..10 {
            let report = pass(
                &mut probe,
                &mut notifier,
                &mut state,
                f64::from(step) * 3600.0,
                &options,
            );
            assert_eq!(report["ok"], true, "{report}");
        }
        assert!(
            notifier.sent.is_empty(),
            "ten hours of changing output sent {:?}",
            notifier.sent
        );
        assert!(state.pending.is_empty());
    }

    #[test]
    fn a_stall_is_timed_from_the_last_output_not_the_first_working_poll() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "working", Some("◆ one\n"))],
            vec![observation("worker", "working", Some("◆ two\n"))],
            vec![observation("worker", "working", Some("◆ two\n"))],
            vec![observation("worker", "working", Some("◆ two\n"))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // Output changes an hour in: the stall clock starts here, not at 0.
        pass(&mut probe, &mut notifier, &mut state, 3600.0, &options);
        pass(
            &mut probe,
            &mut notifier,
            &mut state,
            3600.0 + 1799.0,
            &options,
        );
        assert!(notifier.sent.is_empty());
        let due = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            3600.0 + 1800.0,
            &options,
        );
        assert_eq!(due["episodes"][0]["kind"], "stalled", "{due}");
        assert_eq!(notifier.sent.len(), 1);
        assert!(
            notifier.sent[0].1.contains("no new output"),
            "{}",
            notifier.sent[0].1
        );
    }

    #[test]
    fn idle_needs_a_verdict_only_after_work_was_delivered_and_drained() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();

        // A verdict in the last reply: reported once as finished, never as idle.
        let mut probe = ScriptedProbe(vec![
            vec![observation("done-agent", "idle", Some(DONE_SCREEN))],
            vec![observation("done-agent", "idle", Some(DONE_SCREEN))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 7200.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "child-done", "{report}");
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        notifier.sent.clear();

        // Never sent work, and work still queued: never reported.
        let mut fresh = observation("fresh", "idle", Some(IDLE_SCREEN));
        fresh.has_delivered = false;
        let mut queued = observation("queued", "idle", Some(IDLE_SCREEN));
        queued.has_pending = true;
        let mut probe = ScriptedProbe(vec![
            vec![fresh.clone(), queued.clone()],
            vec![fresh, queued],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 7200.0, &options);
        assert!(notifier.sent.is_empty());

        // Delivered, drained, idle, no verdict: reported after the idle threshold.
        let mut probe = ScriptedProbe(vec![
            vec![observation("quiet", "done", Some(IDLE_SCREEN))],
            vec![observation("quiet", "done", Some(IDLE_SCREEN))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let due = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(due["episodes"][0]["kind"], "idle-no-verdict", "{due}");
        assert_eq!(notifier.sent.len(), 1);
        assert!(
            notifier.sent[0].1.contains("DONE: or BLOCKED:"),
            "{}",
            notifier.sent[0].1
        );
    }

    #[test]
    fn stale_background_count_is_info_once_then_silent_until_it_changes() {
        // #1991: the screen counts shells, none runs, the work list is empty:
        // one info line, silence while unchanged, a changed count re-flags.
        let options = options();
        let footer_one = "● Started the gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
        let footer_two = "● Started the gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 2 shells · ↓ to manage\n";
        let idle = |footer: &'static str, work: Option<WorkSample>| Observation {
            work,
            ..observation("lane-a", "idle", Some(footer))
        };
        let mut gone = FakeProc::default();
        gone.spawn(100, 1, 'S', "claude");
        let mut probe = ScriptedProbe(vec![
            vec![idle(footer_one, sample(&gone, 100, None))],
            vec![idle(footer_one, sample(&gone, 100, None))],
            vec![idle(footer_one, sample(&gone, 100, None))],
            vec![idle(footer_one, sample(&gone, 100, None))],
            vec![idle(footer_two, sample(&gone, 100, None))],
            vec![idle(footer_two, sample(&gone, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let first = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(first["episodes"][0]["kind"], "background-wait", "{first}");
        assert_eq!(first["episodes"][0]["level"], "info", "{first}");
        // #2045: the one info line names the verified clear, and only as a
        // human-confirmed remedy — nothing is cleared automatically.
        assert!(
            first["episodes"][0]["detail"]
                .to_string()
                .contains("agentctl restart lane-a --when-idle"),
            "{first}"
        );
        assert!(
            only_notice(&notifier).contains(
                "if lane-a confirms the entry is stale, clear it with `agentctl restart lane-a --when-idle` (add --stop-background-tasks only after that confirmation); nothing is cleared automatically"
            ),
            "{}",
            only_notice(&notifier)
        );
        assert_eq!(notifier.sent.len(), 1);
        let silent = pass(&mut probe, &mut notifier, &mut state, 1_800.0, &options);
        assert_eq!(silent["episodes"], json!([]), "{silent}");
        assert_eq!(notifier.sent.len(), 1);
        pass(&mut probe, &mut notifier, &mut state, 9_000.0, &options);
        let changed = pass(&mut probe, &mut notifier, &mut state, 9_900.0, &options);
        assert_eq!(
            changed["episodes"][0]["kind"], "background-wait",
            "{changed}"
        );
        assert!(
            changed["episodes"][0]["detail"]
                .to_string()
                .contains("2 shells"),
            "{changed}"
        );
        assert_eq!(changed["episodes"][0]["level"], "info", "{changed}");
    }

    #[test]
    fn a_monitor_or_subagent_is_background_work_never_a_phantom_shell() {
        // #2838 agentctl-model-failure-idle: a monitor and a live
        // sub-agent (the recorded stateless row, under a parent since
        // gone idle) run inside Muse, so no shell in the harness tree
        // proves nothing stale. Each holds the lane to the stall rule,
        // and even the stall notice accuses no phantom shell and
        // suggests no restart. Beside a counted shell with no process,
        // only the shell takes the phantom check.
        let options = options();
        let rule = "─".repeat(40);
        let screen = |rows: &str| {
            format!(
                "◆ Waiting on the gate.\n{rule}\n❯\n{rule}\nmain · ↓ to select\n{rows}  model-a · xhigh · /work · YOLO\n"
            )
        };
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "muse");
        let idle = |screen: &str| Observation {
            work: sample(&proc, 100, None),
            ..observation("lane-a", "idle", Some(screen))
        };
        let recorded = include_str!("../testdata/muse-busy/muse-subagent-panel.txt");
        let subagent = recorded
            .lines()
            .find(|line| line.starts_with("└ ◇ counter ·3"))
            .unwrap();
        for (rows, phrase) in [
            (
                "└ ◆ Watch build END  watching   39h 14m 00s\n".to_owned(),
                "1 background monitor",
            ),
            (format!("{subagent}\n"), "1 background sub-agent"),
        ] {
            let panel = screen(&rows);
            let mut probe = ScriptedProbe(vec![
                vec![idle(&panel)],
                vec![idle(&panel)],
                vec![idle(&panel)],
            ]);
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
            // Past the idle threshold a phantom shell would be due;
            // this is only a stall not yet due.
            let held = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
            assert_eq!(held["episodes"][0]["kind"], "stalled", "{held}");
            assert_eq!(held["episodes"][0]["due"], false, "{held}");
            assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
            let due = pass(&mut probe, &mut notifier, &mut state, 3_600.0, &options);
            assert_eq!(due["episodes"][0]["kind"], "stalled", "{due}");
            let notice = only_notice(&notifier).to_owned();
            assert!(notice.contains(phrase), "{notice}");
            assert!(!notice.contains("phantom"), "{notice}");
            assert!(!notice.contains("agentctl restart"), "{notice}");
        }

        let mixed = screen(
            "├ ◆ Watch build END  watching   39h 14m 00s\n└ ◈ Run the gate  running   19s\n",
        );
        let mut probe = ScriptedProbe(vec![vec![idle(&mixed)], vec![idle(&mixed)]]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let flagged = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(
            flagged["episodes"][0]["kind"], "background-wait",
            "{flagged}"
        );
        let detail = flagged["episodes"][0]["detail"].to_string();
        assert!(detail.contains("(1 background shell)"), "{detail}");
        assert!(!detail.contains("monitor"), "{detail}");
    }

    #[test]
    fn a_reparented_live_background_child_is_named_and_never_called_phantom() {
        // #2225: the counted background shell's long child was
        // re-parented out of the harness tree but still runs in its
        // scope. The notice names its PID and calls nothing phantom;
        // no restart is suggested.
        let options = options();
        let footer = "● Started the gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude");
        proc.spawn(300, 1, 'S', "node await-remote-build");
        let idle = |work: Option<WorkSample>| Observation {
            work,
            ..observation("lane-a", "idle", Some(footer))
        };
        let mut probe = ScriptedProbe(vec![
            vec![idle(sample(&proc, 100, None))],
            vec![idle(sample(&proc, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let flagged = pass(&mut probe, &mut notifier, &mut state, 3_600.0, &options);
        assert_eq!(
            flagged["episodes"][0]["kind"], "background-wait",
            "{flagged}"
        );
        let detail = flagged["episodes"][0]["detail"].to_string();
        assert!(detail.contains("PID 300"), "{detail}");
        assert!(detail.contains("not called phantom"), "{detail}");
        assert!(
            !only_notice(&notifier).contains("agentctl restart"),
            "{}",
            only_notice(&notifier)
        );
    }

    #[test]
    fn an_unreadable_harness_cgroup_makes_the_count_unverified_not_phantom() {
        // #2225: the count says 1 shell, the tree finds none, and the
        // harness's cgroup cannot be read, so the scope cannot be proven
        // empty: the finding is unverified and suggests no restart.
        let options = options();
        let footer = "● Started the gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude");
        proc.cgroup_unreadable(100);
        let idle = |work: Option<WorkSample>| Observation {
            work,
            ..observation("lane-a", "idle", Some(footer))
        };
        let mut probe = ScriptedProbe(vec![
            vec![idle(sample(&proc, 100, None))],
            vec![idle(sample(&proc, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let flagged = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(
            flagged["episodes"][0]["kind"], "background-wait",
            "{flagged}"
        );
        let detail = flagged["episodes"][0]["detail"].to_string();
        assert!(detail.contains("unverified"), "{detail}");
        assert!(
            !only_notice(&notifier).contains("agentctl restart"),
            "{}",
            only_notice(&notifier)
        );
    }

    #[test]
    fn a_scope_notice_counts_and_caps_its_pids_and_root_is_unverified() {
        // #3048: work re-parented out of a sandbox scope only a
        // child still in the tree names is live evidence, however
        // many processes share it; the root cgroup proves none.
        let footer = "● Started the gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
        let flagged = |proc: &FakeProc, at: f64| {
            let options = options();
            let idle = |work: Option<WorkSample>| Observation {
                work,
                ..observation("lane-a", "idle", Some(footer))
            };
            let mut probe = ScriptedProbe(vec![
                vec![idle(sample(proc, 100, None))],
                vec![idle(sample(proc, 100, None))],
            ]);
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(report["episodes"][0]["kind"], "background-wait", "{report}");
            (
                report["episodes"][0]["detail"].to_string(),
                only_notice(&notifier).to_owned(),
            )
        };
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude")
            .in_cgroup(100, "/lane.scope")
            .spawn(150, 100, 'S', "harness-real")
            .in_cgroup(150, "/sandbox.scope");
        for pid in 300..312 {
            proc.spawn(pid, 1, 'S', "shared work")
                .in_cgroup(pid, "/sandbox.scope");
        }
        let (detail, notice) = flagged(&proc, 3_600.0);
        assert!(detail.contains("12 live process(es)"), "{detail}");
        assert!(
            detail.contains("PID 300, 301, 302, 303, 304, 305, 306, 307, and 4 more"),
            "{detail}"
        );
        assert!(!detail.contains("308"), "{detail}");
        assert!(!notice.contains("agentctl restart"), "{notice}");

        // Every lane shares the root cgroup, so it is no membership
        // and no empty scope either.
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude")
            .in_cgroup(100, "/")
            .spawn(900, 1, 'S', "unrelated")
            .in_cgroup(900, "/");
        let (detail, notice) = flagged(&proc, 900.0);
        assert!(detail.contains("root cgroup"), "{detail}");
        assert!(detail.contains("unverified"), "{detail}");
        assert!(!detail.contains("900"), "{detail}");
        assert!(!notice.contains("agentctl restart"), "{notice}");

        // Live scoped evidence is checked before the unverified rest.
        proc.spawn(150, 100, 'S', "harness-real")
            .in_cgroup(150, "/sandbox.scope")
            .spawn(300, 1, 'S', "reparented")
            .in_cgroup(300, "/sandbox.scope/gate.scope");
        let (detail, notice) = flagged(&proc, 3_600.0);
        assert!(detail.contains("PID 300"), "{detail}");
        assert!(detail.contains("not called phantom"), "{detail}");
        assert!(!notice.contains("agentctl restart"), "{notice}");
    }

    // Rows drawn by Claude Code at the bottom of an idle pane while two background shells
    // run, read from a live pane on 2026-10-20: the row that closes the turn, the empty
    // input box, and the footer.
    const BACKGROUND_TURN_END: &str = "● Waiting for the validation gate in the background.\n\n✻ Sautéed for 5m 51s · done 12:44 AM · 2 shells still running\n\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 2 shells · ← 1 agent · ↓ to manage\n";
    // The same pane once the turn row has scrolled away: only the footer counts the work.
    const BACKGROUND_FOOTER_ONLY: &str = "● Waiting for the validation gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
    const BACKGROUND_AGENT_ONLY: &str = "● A reviewer sub-agent is checking the change.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · ← 1 agent · ↓ to manage\n";
    // Claude Code's footer while a turn runs, read from a live pane on 2026-10-20 that Herdr
    // reported idle.
    const WORKING_FOOTER: &str = "● Reading the code.\n\n✽ Orbiting… (5m 38s · ↓ 20.5k tokens)\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · esc to interrupt · ↓ to manage\n";
    // Claude Code's footer with no background work.
    const QUIET_FOOTER: &str = "● Finished the change.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on\n";

    #[test]
    fn background_work_is_read_from_claude_code_rows() {
        assert_eq!(
            background_work(BACKGROUND_TURN_END).as_deref(),
            Some("2 shells")
        );
        assert_eq!(
            background_work(BACKGROUND_FOOTER_ONLY).as_deref(),
            Some("1 shell")
        );
        assert_eq!(
            background_work(BACKGROUND_AGENT_ONLY).as_deref(),
            Some("1 agent")
        );
        assert_eq!(
            background_work("✻ Baked for 2m · done 1:00 AM · 3 shells still running\n").as_deref(),
            Some("3 shells still running")
        );
        assert_eq!(background_work(QUIET_FOOTER), None);
        assert_eq!(
            background_work(WORKING_FOOTER).as_deref(),
            Some("esc to interrupt")
        );
        // The turn's row is history: once the footer no longer counts the work, it is over.
        let ended = BACKGROUND_TURN_END.replace(" · 2 shells · ← 1 agent", "");
        assert_eq!(background_work(&ended), None, "{ended}");
        assert_eq!(background_work(IDLE_SCREEN), None);
        // Prose that mentions shells is not a count, and zero is no work.
        assert_eq!(
            background_work("● I opened 2 shells · then closed them\n"),
            None
        );
        assert_eq!(background_work("  ⏵⏵ auto mode on · 0 shells\n"), None);
        // A count far above the bottom of the screen is old.
        let old = format!("{BACKGROUND_FOOTER_ONLY}{}", "● more text\n".repeat(20));
        assert_eq!(background_work(&old), None);
    }

    #[test]
    fn idle_with_background_work_is_held_to_the_stall_rule() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut probe = ScriptedProbe(vec![
            vec![observation("gating", "idle", Some(BACKGROUND_TURN_END))],
            vec![observation("gating", "idle", Some(BACKGROUND_TURN_END))],
            vec![observation("gating", "idle", Some(BACKGROUND_FOOTER_ONLY))],
            vec![observation("gating", "idle", Some(BACKGROUND_FOOTER_ONLY))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // Past the idle threshold: not idle-no-verdict, and not yet a stall.
        let held = pass(&mut probe, &mut notifier, &mut state, 1000.0, &options);
        assert_eq!(held["episodes"][0]["kind"], "stalled", "{held}");
        assert_eq!(held["episodes"][0]["due"], false, "{held}");
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        // The screen changed at 1100, so the stall is timed from there.
        pass(&mut probe, &mut notifier, &mut state, 1100.0, &options);
        let early = pass(&mut probe, &mut notifier, &mut state, 2800.0, &options);
        assert_eq!(early["episodes"][0]["due"], false, "{early}");
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        let mut probe = ScriptedProbe(vec![vec![observation(
            "gating",
            "idle",
            Some(BACKGROUND_FOOTER_ONLY),
        )]]);
        let due = pass(&mut probe, &mut notifier, &mut state, 2900.0, &options);
        assert_eq!(due["episodes"][0]["kind"], "stalled", "{due}");
        assert_eq!(notifier.sent.len(), 1);
        assert!(
            notifier.sent[0].1.contains("work running (1 shell)"),
            "{}",
            notifier.sent[0].1
        );

        // Once the background work ends, the idle rule applies again from that pass.
        let mut probe = ScriptedProbe(vec![
            vec![observation("gating", "idle", Some(QUIET_FOOTER))],
            vec![observation("gating", "idle", Some(QUIET_FOOTER))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 3000.0, &options);
        let idle = pass(&mut probe, &mut notifier, &mut state, 3900.0, &options);
        assert_eq!(idle["episodes"][0]["kind"], "idle-no-verdict", "{idle}");
        assert_eq!(notifier.sent.len(), 2);
    }

    // Recorded pane text (#1942): a stale footer counting one shell sits in
    // scrollback above the live footer, which counts nothing.
    const STALE_FOOTER: &str = "● Waiting for the validation gate in the background.\n\n❯\u{a0}\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n  ⏵⏵ auto mode on · ↓ to manage\n";

    #[test]
    fn a_stale_footer_in_scrollback_reads_idle_never_background_wait() {
        assert_eq!(background_work(STALE_FOOTER), None);
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut empty = observation("lane", "idle", Some(STALE_FOOTER));
        empty.work = idle_harness();
        let mut probe = ScriptedProbe(vec![vec![empty.clone()], vec![empty]]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 1000.0, &options);
        assert_ne!(report["episodes"][0]["kind"], "background-wait", "{report}");
        assert!(
            notifier
                .sent
                .iter()
                .all(|entry| !entry.1.contains("background work")),
            "{:?}",
            notifier.sent
        );
    }

    #[test]
    fn a_live_process_tree_means_busy_never_safe_to_close() {
        // The safety invariant (#1942): disagreement handling must only make
        // the watcher more conservative. A tool under the harness keeps the
        // agent in the background-wait family while the live footer counts
        // its shells; it is never reclassified idle on the screen's word.
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut stuck = FakeProc::default();
        stuck
            .spawn(100, 1, 'S', "claude")
            .spawn(200, 100, 'S', "/bin/bash -c python3 scripts/validate.py")
            .sleep_in(200, "pipe_read");
        let mut busy = observation("lane", "idle", Some(BACKGROUND_FOOTER_ONLY));
        busy.work = sample(&stuck, 100, None);
        let mut probe = ScriptedProbe(vec![vec![busy.clone()], vec![busy]]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "background-wait", "{report}");
    }

    #[test]
    fn a_stale_footer_without_a_sample_reads_wide_and_stays_stalled() {
        // No process sample means maybe a tool (#1942): the wide read
        // decides, so the pane stalls at the stall threshold instead of
        // reading idle at the idle threshold.
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let bare = observation("lane", "idle", Some(STALE_FOOTER));
        let mut probe = ScriptedProbe(vec![vec![bare.clone()], vec![bare.clone()], vec![bare]]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let middle = pass(&mut probe, &mut notifier, &mut state, 1000.0, &options);
        assert_ne!(middle["episodes"][0]["kind"], "idle-no-verdict", "{middle}");
        let late = pass(&mut probe, &mut notifier, &mut state, 2900.0, &options);
        assert_eq!(late["episodes"][0]["kind"], "stalled", "{late}");
    }

    #[test]
    fn wrapped_and_buried_footers_read_wide_only_with_a_live_tool() {
        // A footer wrapped on a narrow pane, and a count row with another
        // separator row below it: the narrow read sees neither (#1942), the
        // wide read sees both, and classify uses the wide read only while a
        // tool runs under the harness.
        let wrapped = "● Working.\n\n❯\n  ⏵⏵ auto mode on · 2 shells · ← 1\nagent · ↓ to manage\n";
        let buried =
            "● Working.\n\n❯\n  ⏵⏵ auto mode on · 2 shells · ↓ to manage\n  statusline · ready\n";
        for screen in [wrapped, buried] {
            assert_eq!(background_work(screen), None, "{screen}");
            assert_eq!(
                crate::harness::claude::background_work_wide(screen).as_deref(),
                Some("2 shells"),
                "{screen}"
            );
        }
        let options = options();
        for screen in [wrapped, buried] {
            let mut stuck = FakeProc::default();
            stuck
                .spawn(100, 1, 'S', "claude")
                .spawn(200, 100, 'S', "/bin/bash -c python3 scripts/validate.py")
                .sleep_in(200, "pipe_read");
            let mut busy = observation("lane", "idle", Some(screen));
            busy.work = sample(&stuck, 100, None);
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            let mut probe = ScriptedProbe(vec![vec![busy.clone()], vec![busy]]);
            pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
            let report = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
            assert_eq!(report["episodes"][0]["kind"], "background-wait", "{report}");
        }
    }

    #[test]
    fn a_quiet_footer_with_a_progressing_tool_is_never_idle() {
        // The tool burned more CPU between passes, so it is progressing:
        // this pass stays quiet, never idle-no-verdict (#1942).
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let early = Observation {
            work: busy_harness(10),
            ..observation("lane", "idle", Some(QUIET_FOOTER))
        };
        let later = Observation {
            work: busy_harness(50),
            ..observation("lane", "idle", Some(QUIET_FOOTER))
        };
        let mut probe = ScriptedProbe(vec![vec![early], vec![later]]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(report["episodes"], json!([]), "{report}");
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
    }

    #[test]
    fn a_stale_footer_with_a_live_tool_stays_background_wait() {
        // The stale-footer shape itself, with a stuck tool under the
        // harness: the wide read keeps the background-wait (#1942).
        let options = options();
        let mut stuck = FakeProc::default();
        stuck
            .spawn(100, 1, 'S', "claude")
            .spawn(200, 100, 'S', "/bin/bash -c python3 scripts/validate.py")
            .sleep_in(200, "pipe_read");
        let mut busy = observation("lane", "idle", Some(STALE_FOOTER));
        busy.work = sample(&stuck, 100, None);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut probe = ScriptedProbe(vec![vec![busy.clone()], vec![busy]]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "background-wait", "{report}");
    }

    #[test]
    fn a_pane_with_a_foreground_process_is_never_a_bare_shell_close() {
        // The closing side of the invariant (#1942): tab hygiene closes only
        // unclaimed panes with no foreground process, however idle they look.
        use crate::tabs::{plan, PaneFacts, TabAction};
        let panes = vec![PaneFacts {
            pane_id: "w1:p1".to_owned(),
            tab_id: "w1:t1".to_owned(),
            workspace_id: "w1".to_owned(),
            label: Some("lane".to_owned()),
            idle_shell: Some(false),
            composer_text: false,
            foreground: "muse".to_owned(),
            cwd: "/work/slot".to_owned(),
            terminal_id: None,
        }];
        let mut bare = std::collections::BTreeMap::new();
        bare.insert("w1:p1".to_owned(), 0.0);
        let agents = vec![crate::tabs::AgentFacts {
            name: "other".to_owned(),
            adapter: "herdr".to_owned(),
            backend: "herdr".to_owned(),
            pane_id: Some("w1:p0".to_owned()),
            viewer_tab_id: None,
            lifecycle: "running".to_owned(),
            headless: false,
            viewer_is_tail: false,
            viewer_created_at: None,
            harness_anchor: false,
            cwd: "/work/slot".to_owned(),
            live_proven: true,
            workspace_id: Some("w1".to_owned()),
            terminal_id: None,
        }];
        let order = vec![("w1".to_owned(), "w1:t1".to_owned())];
        let (_rows, actions) = plan(
            &panes,
            &order,
            &agents,
            &bare,
            &std::collections::BTreeMap::new(),
            10_000.0,
            600.0,
            &crate::tabs::Evidence::complete("w1"),
        );
        assert!(
            !actions.iter().any(|action| matches!(
                action,
                TabAction::ClosePane { .. } | TabAction::CloseTab { .. }
            )),
            "{actions:?}"
        );
    }

    fn generic(name: &str, screen: &str) -> Observation {
        Observation {
            harness: Some(crate::unknown_harness::HARNESS.to_owned()),
            ..observation(name, "unknown", Some(screen))
        }
    }

    #[test]
    fn an_unknown_harness_is_idle_once_its_screen_stops_changing() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        // A screen that changes every pass is working, whatever Herdr's status says.
        for (index, screen) in ["out 1\n> ", "out 2\n> ", "out 3\n> "].iter().enumerate() {
            let mut probe = ScriptedProbe(vec![vec![generic("orc", screen)]]);
            let report = pass(
                &mut probe,
                &mut notifier,
                &mut state,
                60.0 * index as f64,
                &options,
            );
            assert!(
                report["episodes"].as_array().unwrap().is_empty(),
                "{report}"
            );
        }
        // Then it holds still: idle, timed from its last change, reported at the threshold.
        let mut probe = ScriptedProbe(vec![vec![generic("orc", "out 3\n> ")]]);
        let report = pass(&mut probe, &mut notifier, &mut state, 180.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "idle-no-verdict", "{report}");
        assert_eq!(report["episodes"][0]["since"], 120.0, "{report}");
        assert!(notifier.sent.is_empty());
        let mut probe = ScriptedProbe(vec![vec![generic("orc", "out 3\n> ")]]);
        pass(
            &mut probe,
            &mut notifier,
            &mut state,
            120.0 + 900.0,
            &options,
        );
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    }

    #[test]
    fn an_unknown_harness_finishes_with_a_verdict_line_on_a_still_screen() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screen = "working on it\nDONE: the gate is green at abc1234\n> ";
        let mut probe = ScriptedProbe(vec![
            vec![generic("orc", screen)],
            vec![generic("orc", screen)],
        ]);
        // First seen this pass: not yet known to be still.
        let first = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert!(first["episodes"].as_array().unwrap().is_empty(), "{first}");
        let second = pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
        assert_eq!(second["episodes"][0]["kind"], "child-done", "{second}");
    }

    #[test]
    fn an_unknown_harness_at_a_menu_is_at_a_prompt() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut probe = ScriptedProbe(vec![vec![generic(
            "orc",
            "Run rm -rf build?\n❯ 1. Allow once\n  2. Deny\n",
        )]]);
        let report = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "approval-prompt", "{report}");
    }

    #[test]
    fn idle_is_timed_from_the_last_screen_change() {
        // Herdr said idle while the agent's output kept changing: no idle report until the
        // screen has held still for the idle threshold.
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screens = ["● step one\n❯\n", "● step two\n❯\n", "● step three\n❯\n"];
        for (index, screen) in screens.iter().enumerate() {
            let mut probe = ScriptedProbe(vec![vec![observation("busy", "idle", Some(screen))]]);
            let at = 600.0 * index as f64;
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(report["episodes"][0]["kind"], "idle-no-verdict", "{report}");
            assert_eq!(report["episodes"][0]["since"], at, "{report}");
        }
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        let mut probe = ScriptedProbe(vec![vec![observation("busy", "idle", Some(screens[2]))]]);
        pass(
            &mut probe,
            &mut notifier,
            &mut state,
            1200.0 + 900.0,
            &options,
        );
        assert_eq!(notifier.sent.len(), 1);

        // A footer that says a turn runs holds an idle-status agent to the stall rule.
        let mut state = WatchState::default();
        let mut probe = ScriptedProbe(vec![
            vec![observation("streaming", "idle", Some(WORKING_FOOTER))],
            vec![observation("streaming", "idle", Some(WORKING_FOOTER))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let held = pass(&mut probe, &mut notifier, &mut state, 1000.0, &options);
        assert_eq!(held["episodes"][0]["kind"], "stalled", "{held}");
        assert_eq!(notifier.sent.len(), 1);
    }

    // Claude Code scrolled up while it works, from a live pane on 2026-10-20: the frozen
    // transcript, the divider where the new messages begin, the pill at the end of the last row
    // above the input box, the input box between its rules, and the footer.
    const SCROLLED_WORKING: &str = "● Bash(python3 - \"$P\" <<'EOF'\n      import sys…)\n  ⎿  # DBG3 two channels read\n     … +2 lines\n\n──────────────── 16 new messages ────────────────\n\n● Bash(python3 - \"$P\" <<'EOF'\n      import sys,re…)                    16 new messages (ctrl+End) ↓\n\n────────────────────────────────────────\n❯\u{a0}\n────────────────────────────────────────\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent\n";
    // A pane of the shape the watcher reported stalled on 2026-10-20: a live capture's turn
    // row with its pill drawn over it, and a footer counting the validation run in a
    // background shell.
    const SCROLLED_GATING: &str = "● The validation gate is running on the rebased HEAD. I'll push only if it passes.\n\n✻ Sautéed for 23m 29s · done 10:02 PM                         7 new messages (ctrl+End) ↓\n\n────────────────────────────────────────\n❯\u{a0}\n────────────────────────────────────────\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
    // The same kind of pane at the bottom of its view, from a live pane on 2026-10-20: the
    // running turn's timer is the last row above the input box.
    const LIVE_WORKING: &str = "● Foreground long-running command with streaming output · 44s\n  ⎿  $ for i in $(seq 1 65); do echo \"tick $i\"; sleep 1; done (45s · 46 lines)\n     (ctrl+b to run in background)\n\n✢ Processing… (4m 19s · ↓ 13.1k tokens)\n\n────────────────────────────────────────\n❯\n────────────────────────────────────────\n  ⏵⏵ auto mode on · 1 shell · esc to interrupt · ← 1 agent · ↓ to manage\n";
    const RULED_IDLE: &str = "● Finished the change.\n\n────────────────────────────────────────\n❯\u{a0}\n────────────────────────────────────────\n  ⏵⏵ auto mode on\n";

    /// [`SCROLLED_WORKING`] with nothing running in its footer, as an idle agent's would be.
    fn scrolled_quiet() -> String {
        SCROLLED_WORKING.replace(" · ← 1 agent", "")
    }

    #[test]
    fn a_scrolled_view_is_read_from_the_row_above_the_input_box() {
        assert_eq!(scrolled_below(SCROLLED_WORKING), Some(16));
        assert_eq!(scrolled_below(SCROLLED_GATING), Some(7));
        assert_eq!(
            scrolled_below(&SCROLLED_GATING.replace("7 new messages", "1 new message")),
            Some(1)
        );
        // The footer under the input box is still live while the view is scrolled.
        assert_eq!(background_work(SCROLLED_GATING).as_deref(), Some("1 shell"));
        for screen in [
            LIVE_WORKING,
            RULED_IDLE,
            IDLE_SCREEN,
            DONE_SCREEN,
            QUIET_FOOTER,
            WORKING_FOOTER,
            BACKGROUND_TURN_END,
            BACKGROUND_FOOTER_ONLY,
        ] {
            assert_eq!(scrolled_below(screen), None, "{screen}");
        }
        // The divider alone, which marks where new messages begin, is not the pill.
        let divider_only =
            SCROLLED_WORKING.replace("                    16 new messages (ctrl+End) ↓", "");
        assert_eq!(scrolled_below(&divider_only), None, "{divider_only}");
        // A transcript that quotes the pill anywhere but at the end of that one row is not a
        // scrolled view.
        let quoted = RULED_IDLE.replace(
            "● Finished the change.",
            "● Scrolled up it reads 7 new messages (ctrl+End) ↓\n● Finished the change.",
        );
        assert_eq!(scrolled_below(&quoted), None, "{quoted}");
        let inline = RULED_IDLE.replace(
            "● Finished the change.",
            "● It reads `7 new messages (ctrl+End) ↓` there.",
        );
        assert_eq!(scrolled_below(&inline), None, "{inline}");
        // No input box in view, and a zero count, are not a scrolled view either.
        assert_eq!(
            scrolled_below("● x    16 new messages (ctrl+End) ↓\n"),
            None
        );
        // A pill drawn flush against the row it covers still gives its count.
        assert_eq!(
            scrolled_below(&SCROLLED_WORKING.replace("…)                    16 new", "…)16 new")),
            Some(16)
        );
        assert_eq!(
            scrolled_below(&SCROLLED_GATING.replace("7 new", "0 new")),
            None
        );
    }

    #[test]
    fn a_scrolled_view_is_never_reported_stalled_or_idle() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        // Working, idle with a background shell (the 2026-10-20 report), and idle with no
        // verdict in view, each frozen for two hours: the verdict, the turn's timer, and the
        // newest output are all below the view.
        let screens = [
            observation("working", "working", Some(SCROLLED_WORKING)),
            observation("gating", "idle", Some(SCROLLED_GATING)),
            observation("quiet", "idle", Some(&scrolled_quiet())),
        ];
        for at in [0.0, 1800.0, 3600.0, 7200.0] {
            let mut probe = ScriptedProbe(vec![screens.to_vec()]);
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(report["episodes"], json!([]), "{report}");
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["scrolled"][1]["agent"], "gating", "{report}");
            assert_eq!(report["scrolled"][1]["new_messages"], 7, "{report}");
        }
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        assert!(state.pending.is_empty());

        // A prompt is drawn at the bottom, so it is still reported from a scrolled pane.
        let prompted = SCROLLED_GATING.replace(
            "  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n",
            "Do you want to proceed?\n❯ 1. Yes\n",
        );
        let mut probe = ScriptedProbe(vec![
            vec![observation("asking", "idle", Some(&prompted))],
            vec![observation("asking", "idle", Some(&prompted))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let due = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(due["episodes"][0]["kind"], "approval-prompt", "{due}");
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn a_growing_new_message_count_is_progress() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let more =
            SCROLLED_WORKING.replace("16 new messages (ctrl+End)", "17 new messages (ctrl+End)");
        let mut probe = ScriptedProbe(vec![
            vec![observation("working", "working", Some(SCROLLED_WORKING))],
            vec![observation("working", "working", Some(SCROLLED_WORKING))],
            vec![observation("working", "working", Some(&more))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert_eq!(state.agents["working"].screen_changed_at, 0.0);
        pass(&mut probe, &mut notifier, &mut state, 1200.0, &options);
        assert_eq!(state.agents["working"].screen_changed_at, 1200.0);
    }

    #[test]
    fn scrolling_back_down_starts_the_clocks_again() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        // Scrolled for two hours, then back at the bottom of a stalled screen: the stall is
        // timed from the return.
        for at in [0.0, 3600.0, 7200.0] {
            let mut probe = ScriptedProbe(vec![vec![observation(
                "working",
                "working",
                Some(SCROLLED_WORKING),
            )]]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
        }
        for at in [7260.0, 7260.0 + 1799.0] {
            let mut probe = ScriptedProbe(vec![vec![observation(
                "working",
                "working",
                Some(LIVE_WORKING),
            )]]);
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(report["episodes"][0]["since"], 7260.0, "{report}");
        }
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        let mut probe = ScriptedProbe(vec![vec![observation(
            "working",
            "working",
            Some(LIVE_WORKING),
        )]]);
        let due = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            7260.0 + 1800.0,
            &options,
        );
        assert_eq!(due["episodes"][0]["kind"], "stalled", "{due}");
        assert_eq!(notifier.sent.len(), 1);

        // Idle with no verdict, timed past its threshold before the view was scrolled: the
        // scroll drops the unreported episode, so the return starts a fresh idle clock.
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        for (at, screen) in [
            (0.0, RULED_IDLE),
            (899.0, scrolled_quiet().as_str()),
            (960.0, RULED_IDLE),
            (960.0 + 899.0, RULED_IDLE),
        ] {
            let mut probe = ScriptedProbe(vec![vec![observation("quiet", "idle", Some(screen))]]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
        }
        assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
        let mut probe = ScriptedProbe(vec![vec![observation("quiet", "idle", Some(RULED_IDLE))]]);
        pass(
            &mut probe,
            &mut notifier,
            &mut state,
            960.0 + 900.0,
            &options,
        );
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn a_reported_episode_is_held_through_a_scroll_and_not_reported_twice() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for at in [0.0, 900.0] {
            let mut probe =
                ScriptedProbe(vec![vec![observation("quiet", "idle", Some(RULED_IDLE))]]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
        }
        assert_eq!(notifier.sent.len(), 1);
        let mut probe = ScriptedProbe(vec![vec![observation(
            "quiet",
            "idle",
            Some(&scrolled_quiet()),
        )]]);
        let held = pass(&mut probe, &mut notifier, &mut state, 1000.0, &options);
        assert_eq!(held["episodes"][0]["kind"], "idle-no-verdict", "{held}");
        assert_eq!(held["episodes"][0]["reported"], true, "{held}");
        assert!(
            held["episodes"][0]["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("16 new message(s)")),
            "{held}"
        );
        for at in [1100.0, 5000.0] {
            let mut probe =
                ScriptedProbe(vec![vec![observation("quiet", "idle", Some(RULED_IDLE))]]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
        }
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
    }

    #[test]
    fn a_standing_agent_rests_idle_without_notice_but_keeps_every_other_one() {
        // #901 watch-standing-agents.
        let standing = |status: &str, screen: Option<&str>| {
            let mut row = observation("reviewer", status, screen);
            row.standing = true;
            row
        };
        let run = |rows: Vec<Observation>, at: &[f64], options: &WatchAgentsOptions| {
            let mut probe = ScriptedProbe(at.iter().map(|_| rows.clone()).collect());
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            let mut report = Value::Null;
            for now in at {
                report = pass(&mut probe, &mut notifier, &mut state, *now, options);
            }
            (report, notifier.sent.len())
        };
        let options = options();
        // Idle past the idle threshold with no verdict: no episode and no notice, and the pass
        // lists it as standing.
        let (idle, sent) = run(
            vec![standing("idle", Some(IDLE_SCREEN))],
            &[0.0, 7200.0],
            &options,
        );
        assert_eq!(idle["episodes"], json!([]), "{idle}");
        assert_eq!(idle["standing"], json!(["reviewer"]), "{idle}");
        assert_eq!(sent, 0);
        // The same agent at an approval prompt, dead, or stalled while working is reported.
        let (prompt, sent) = run(
            vec![standing("idle", Some(PROMPT_SCREEN))],
            &[0.0, 900.0],
            &options,
        );
        assert_eq!(prompt["episodes"][0]["kind"], "approval-prompt", "{prompt}");
        assert_eq!(sent, 1);
        let mut gone = standing("gone", None);
        gone.detail = "pane is gone".to_owned();
        let (dead, sent) = run(vec![gone], &[0.0, 300.0], &options);
        assert_eq!(dead["episodes"][0]["kind"], "dead", "{dead}");
        assert_eq!(sent, 1);
        let (stalled, sent) = run(
            vec![standing("working", Some("◆ two\n"))],
            &[0.0, 1800.0],
            &options,
        );
        assert_eq!(stalled["episodes"][0]["kind"], "stalled", "{stalled}");
        assert_eq!(sent, 1);
        // Not standing (`--no-standing`): the idle notice is back. `--standing NAME` exempts an
        // agent for this watcher alone.
        let (idle, sent) = run(
            vec![observation("reviewer", "idle", Some(IDLE_SCREEN))],
            &[0.0, 7200.0],
            &options,
        );
        assert_eq!(idle["episodes"][0]["kind"], "idle-no-verdict", "{idle}");
        assert_eq!(idle["standing"], json!([]), "{idle}");
        assert_eq!(sent, 1);
        let mut named = options.clone();
        named.standing = vec!["reviewer".to_owned()];
        let (idle, sent) = run(
            vec![observation("reviewer", "idle", Some(IDLE_SCREEN))],
            &[0.0, 7200.0],
            &named,
        );
        assert_eq!(idle["episodes"], json!([]), "{idle}");
        assert_eq!(idle["standing"], json!(["reviewer"]), "{idle}");
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_dead_harness_is_reported_once() {
        let options = options();
        let gone = || {
            let mut row = observation("worker", "gone", None);
            row.detail = "pane is gone".to_owned();
            row
        };
        let mut probe = ScriptedProbe(vec![vec![gone()], vec![gone()], vec![gone()]]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let due = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(due["episodes"][0]["kind"], "dead", "{due}");
        pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert!(
            notifier.sent[0].1.contains("pane is gone"),
            "{}",
            notifier.sent[0].1
        );
    }

    #[test]
    fn a_failed_send_keeps_the_notice_queued_under_the_same_id() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier {
            fail_attempts: 1,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let failed = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(failed["notice"]["sent"], false, "{failed}");
        assert_eq!(state.pending.len(), 1, "the notice is not lost");
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert_eq!(notifier.attempts.len(), 2);
        assert_eq!(
            notifier.attempts[0], notifier.attempts[1],
            "the retry reuses the message ID"
        );
        assert!(state.pending.is_empty());
    }

    #[test]
    fn notices_batch_and_wait_out_the_rate_limit() {
        let mut options = options();
        // Idleness, which waits out the rate limit: a blocked agent would not.
        options.idle = Duration::from_secs(300);
        options.min_notice_interval = Duration::from_secs(600);
        let pair = || {
            vec![
                observation("one", "idle", Some(IDLE_SCREEN)),
                observation("two", "idle", Some(IDLE_SCREEN)),
            ]
        };
        let trio = || {
            let mut rows = pair();
            rows.push(observation("three", "idle", Some(IDLE_SCREEN)));
            rows
        };
        let mut probe = ScriptedProbe(vec![pair(), pair(), trio(), trio(), trio()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let due = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(due["notice"]["notices"], 2, "{due}");
        assert_eq!(notifier.sent.len(), 1, "both episodes ride in one message");
        // `three` has been stuck since its first poll at 360; it comes due at 660,
        // inside the rate-limit window that ends at 900.
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        let held = pass(&mut probe, &mut notifier, &mut state, 660.0, &options);
        assert_eq!(held["notice"]["reason"], "rate limited", "{held}");
        assert_eq!(notifier.sent.len(), 1);
        pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(notifier.sent.len(), 2);
        assert!(
            notifier.sent[1].1.contains("three"),
            "{}",
            notifier.sent[1].1
        );
    }

    #[test]
    fn a_prompt_phrase_deep_in_the_transcript_is_not_a_prompt() {
        // An agent discussing approval prompts quotes the phrase far above its
        // composer; only the bottom of the screen can hold a live prompt.
        let mut screen = String::from("Would you like to run the following command?\n");
        for index in 0..40 {
            screen.push_str(&format!("◆ discussed line {index}\n"));
        }
        screen.push_str("DONE: discussed it\n❯\n");
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(&screen))],
            vec![observation("worker", "idle", Some(&screen))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 7200.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "child-done", "{report}");
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        assert!(
            !notifier.sent[0].1.contains("Would you like"),
            "{}",
            notifier.sent[0].1
        );
    }

    #[test]
    fn a_restart_does_not_report_an_episode_twice() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        // The watcher restarts: state comes back from its JSON file unchanged.
        let restored: WatchState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        let mut state = restored;
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn check_only_never_sends_and_never_consumes_the_report() {
        let mut options = options();
        options.check_only = true;
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(report["episodes"][0]["reported"], false, "{report}");
        assert_eq!(report["episodes"][0]["due"], true, "{report}");
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["notice"]["reason"], "check only", "{report}");
        assert!(notifier.sent.is_empty());
        assert!(state.pending.is_empty(), "a dry run queues nothing");
        // The same episode is still owed its one report by a real run.
        options.check_only = false;
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn an_unreadable_screen_holds_the_episode_clock() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", None)],
            vec![observation("worker", "idle", None)],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let held = pass(&mut probe, &mut notifier, &mut state, 120.0, &options);
        assert_eq!(held["episodes"][0]["kind"], "approval-prompt", "{held}");
        pass(&mut probe, &mut notifier, &mut state, 240.0, &options);
        assert!(notifier.sent.is_empty());
        // The clock ran from the first sighting, through the unreadable passes.
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(
            notifier.sent.len(),
            1,
            "transient read failures did not reset the clock"
        );
    }

    #[test]
    fn a_recovered_agent_withdraws_its_unsent_notice() {
        let mut options = options();
        // Idleness, which waits out the rate limit: a blocked agent would not.
        options.idle = Duration::from_secs(300);
        options.min_notice_interval = Duration::from_secs(3600);
        // Seed a sent notice so the rate limit holds the next one back.
        let mut probe = ScriptedProbe(vec![
            vec![observation("first", "idle", Some(IDLE_SCREEN))],
            vec![observation("first", "idle", Some(IDLE_SCREEN))],
            vec![observation("second", "idle", Some(IDLE_SCREEN))],
            vec![observation("second", "idle", Some(IDLE_SCREEN))],
            vec![observation(
                "second",
                "working",
                Some("◆ recovered and working\n"),
            )],
            vec![observation("second", "working", Some("◆ still working\n"))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        let held = pass(&mut probe, &mut notifier, &mut state, 660.0, &options);
        assert_eq!(held["notice"]["reason"], "rate limited", "{held}");
        assert_eq!(state.pending.len(), 1);
        pass(&mut probe, &mut notifier, &mut state, 720.0, &options);
        assert!(
            state.pending.is_empty(),
            "recovery withdrew the owed notice"
        );
        pass(&mut probe, &mut notifier, &mut state, 7200.0, &options);
        assert_eq!(
            notifier.sent.len(),
            1,
            "the recovered agent was never reported"
        );
    }

    #[test]
    fn an_absent_pass_neither_drops_nor_restarts_an_episode() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.sent.len(), 1, "the clock survived the absent pass");
    }

    #[test]
    fn a_crash_before_the_state_write_rederives_the_same_batch_id() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
            vec![observation("worker", "idle", Some(PROMPT_SCREEN))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // The watcher queues the batch, then dies before persisting the pass:
        // the restored state is the snapshot from before the due pass.
        let snapshot: WatchState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.attempts.len(), 1);
        let mut state = snapshot;
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.attempts.len(), 2);
        assert_eq!(
            notifier.attempts[0], notifier.attempts[1],
            "the same batch ID lets the coordinator's queue dedupe the retry"
        );
    }

    #[test]
    fn requeue_attempt_ids_are_a_stable_chain() {
        assert_eq!(attempt_message_id("agent-watch-x", 0), "agent-watch-x");
        assert_eq!(attempt_message_id("agent-watch-x", 1), "agent-watch-x-r1");
        assert_eq!(attempt_message_id("agent-watch-x", 3), "agent-watch-x-r3");
    }

    const RULE: &str = "────────────────────────────────────────";

    /// A Muse pane after a long closing reply, shaped like the 2026-10-21 case the watcher
    /// misread: the reply opens with its verdict behind Muse's bullet, far above the bottom.
    fn muse_long_reply() -> String {
        let details: String = (1..=60)
            .map(|index| format!("  - detail line {index} of the closing report\n"))
            .collect();
        format!(
            "  Muse Code 1.4.14\n\n❯ Land both items and report.\n  DONE: is how the reply must start, or BLOCKED:.\n\n◆ Finished · Run the gate · 38m · ctrl+o\n└ validate: OK\n\n◆ DONE: Both items are on main.\n{details}\n◆ Worked for 41m 2s · 11:30 PM · 21/Oct\n\n{RULE}\n❯\n{RULE}\n  model · xhigh · ~/work/project\n"
        )
    }

    #[test]
    fn the_verdict_is_read_from_the_start_of_the_last_reply() {
        let markers = options().markers;
        let verdict = |screen: &str| verdict_line(screen, &markers);
        assert_eq!(
            verdict(&muse_long_reply()).as_deref(),
            Some("DONE: Both items are on main.")
        );
        let claude = format!(
            "❯ do it\n\n● Bash(make validate)\n  ⎿  validate: OK\n\n● DONE: landed abc123\n\n  More detail.\n\n✻ Baked for 5m · done 1:00 AM\n\n{RULE}\n❯\u{a0}\n{RULE}\n  ⏵⏵ auto mode on\n"
        );
        assert_eq!(verdict(&claude).as_deref(), Some("DONE: landed abc123"));
        let codex = "› fix the bug\n\n• Edited src/lib.rs (+3 -1)\n\n• BLOCKED: the schema needs the owner's call\n\n› Ask Codex to do anything\n\n  80% context left\n";
        assert_eq!(
            verdict(codex).as_deref(),
            Some("BLOCKED: the schema needs the owner's call")
        );
        // A verdict that closes the reply as its own paragraph still counts.
        assert_eq!(
            verdict(DONE_SCREEN).as_deref(),
            Some("DONE: the thing is complete")
        );
        // A screen with no reply bullets is read the old way, near the bottom.
        assert_eq!(
            verdict("plain output\nDONE: ok\n$ \n").as_deref(),
            Some("DONE: ok")
        );
        // An older turn's verdict above a newer prompt is not this turn's.
        let older = format!(
            "● DONE: the first task is finished\n\n❯ also do the second thing\n\n● Which branch should the second change go on?\n\n{RULE}\n❯\u{a0}\n{RULE}\n  ⏵⏵ auto mode on\n"
        );
        assert_eq!(verdict(&older), None);
        // Nor is the prompt's own text, even a line of it that starts with a marker.
        let brief = format!(
            "❯ You are a worker.\n  DONE:\n  1. write a handoff\n\n● Read the brief; starting.\n\n{RULE}\n❯\u{a0}\n{RULE}\n"
        );
        assert_eq!(verdict(&brief), None);
        // A draft in the composer is not a user turn that hides the reply above it.
        let drafted = claude.replace("❯\u{a0}\n", "❯ next: rebase\n");
        assert_eq!(verdict(&drafted).as_deref(), Some("DONE: landed abc123"));
    }

    #[test]
    fn a_long_muse_reply_that_opens_with_its_verdict_is_a_finish_not_silence() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let screen = muse_long_reply();
        for at in [0.0, 900.0, 1800.0] {
            let mut probe =
                ScriptedProbe(vec![vec![observation("mu-panettl", "idle", Some(&screen))]]);
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(report["episodes"][0]["kind"], "child-done", "{report}");
        }
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        assert!(
            notifier.sent[0].1.contains("DONE: Both items are on main."),
            "{}",
            notifier.sent[0].1
        );
    }

    #[test]
    fn a_finished_child_waits_for_the_next_digest() {
        let mut options = options();
        // Idleness, which waits out the rate limit: a blocked agent would not.
        options.idle = Duration::from_secs(300);
        options.min_notice_interval = Duration::from_secs(600);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let asking = || observation("asker", "idle", Some(IDLE_SCREEN));
        let finished = || observation("finisher", "idle", Some(DONE_SCREEN));
        let late = || observation("late-asker", "idle", Some(IDLE_SCREEN));
        let mut probe = ScriptedProbe(vec![
            vec![asking()],
            vec![asking()],
            vec![asking(), finished(), late()],
            vec![asking(), finished(), late()],
            vec![asking(), finished(), late()],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let first = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(first["notice"]["sent"], true, "{first}");
        // Inside the interval opened at 300, the finish waits (#3014), and
        // its report row says so.
        let done = pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        assert_eq!(done["child_done"][0]["sent"], false, "{done}");
        assert_eq!(done["child_done"][0]["waiting"], true, "{done}");
        assert_eq!(done["notice"]["reason"], "rate limited", "{done}");
        assert_eq!(notifier.sent.len(), 1);
        // `late-asker` comes due at 660, still inside the interval. At 900
        // both ride one digest, in the order they became due.
        let held = pass(&mut probe, &mut notifier, &mut state, 660.0, &options);
        assert_eq!(held["notice"]["reason"], "rate limited", "{held}");
        let digest = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(notifier.sent.len(), 2, "{:?}", notifier.sent);
        let text = &notifier.sent[1].1;
        assert!(
            text.contains(
                "- finisher: finished its turn with a verdict (DONE: the thing is complete)"
            ),
            "{text}"
        );
        assert!(
            text.find("- finisher:").unwrap() < text.find("- late-asker:").unwrap(),
            "{text}"
        );
        assert_eq!(notifier.sent[1].0, "coordinator");
        assert_eq!(digest["child_done"][0]["sent"], true, "{digest}");
        assert_eq!(
            digest["child_done"][0]["digest"].as_str(),
            Some(notifier.sent[1].2.as_str()),
            "{digest}"
        );
    }

    #[test]
    fn a_finish_goes_to_the_childs_manager_and_to_the_coordinator_if_it_cannot_take_it() {
        let options = options();
        let finished = |name: &str| Observation {
            recipient: Some("lieutenant".to_owned()),
            ..observation(name, "idle", Some(DONE_SCREEN))
        };
        let mut probe = ScriptedProbe(vec![vec![finished("worker")], vec![finished("other")]]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let done = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert_eq!(done["child_done"][0]["sent"], true, "{done}");
        assert_eq!(
            notifier.sent[0].0, "lieutenant",
            "the manager hears of its own child"
        );
        notifier.fail_attempts = 1;
        let redirected = pass(&mut probe, &mut notifier, &mut state, 10.0, &options);
        assert_eq!(redirected["child_done"][0]["sent"], true, "{redirected}");
        assert_eq!(notifier.sent[1].0, "coordinator");
        assert!(state.pending.is_empty());
    }

    #[test]
    fn a_finish_is_reported_once_per_turn() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let second = DONE_SCREEN.replace("the thing is complete", "the follow-up is complete");
        for (at, status, screen, sent) in [
            (0.0, "idle", DONE_SCREEN, 1),
            (60.0, "idle", DONE_SCREEN, 1),
            // A new verdict line is a new turn, even with no working pass seen between.
            (120.0, "idle", second.as_str(), 2),
            (180.0, "idle", second.as_str(), 2),
            (240.0, "working", "◆ working on the next task\n", 2),
            // The same line again after a working pass is a new turn too.
            (300.0, "idle", second.as_str(), 3),
        ] {
            let mut probe = ScriptedProbe(vec![vec![observation("worker", status, Some(screen))]]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(notifier.sent.len(), sent, "at {at}: {:?}", notifier.sent);
        }
    }

    #[test]
    fn a_mass_screen_change_does_not_renotify_an_unchanged_verdict() {
        // #1226: every pane's screen changes at one instant (a Herdr-wide
        // redraw or a resize that rewraps the verdict line), and a later
        // pass transiently loses the verdict altogether. Neither may
        // re-notify a verdict that was already reported; only a genuinely
        // new turn may.
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let done_b = "◆ finished the other thing\nDONE: the other thing is complete\n❯\n";
        let rewrapped_a = "◆ finished the thing\nDONE: the thing is\ncomplete\n❯\n";
        let changed_b =
            "◆ finished the other thing\nDONE: the other thing is complete\n· redrawn ·\n❯\n";
        let hidden = "● Finished the change.\n\n❯\u{a0}\n";
        let steps: Vec<(f64, Vec<Observation>, usize)> = vec![
            (
                0.0,
                vec![
                    observation("worker-a", "idle", Some(DONE_SCREEN)),
                    observation("worker-b", "idle", Some(done_b)),
                ],
                // Both finishes in one digest (#3014).
                1,
            ),
            // The mass change: both screens change at the same instant,
            // one verdict rewrapped onto two rows, the other untouched
            // apart from a new footer row.
            (
                60.0,
                vec![
                    observation("worker-a", "idle", Some(rewrapped_a)),
                    observation("worker-b", "idle", Some(changed_b)),
                ],
                1,
            ),
            // A transient pass in which no verdict is visible at all.
            (
                120.0,
                vec![
                    observation("worker-a", "idle", Some(hidden)),
                    observation("worker-b", "idle", Some(hidden)),
                ],
                1,
            ),
            // The original screens again: still the same two finishes.
            (
                180.0,
                vec![
                    observation("worker-a", "idle", Some(DONE_SCREEN)),
                    observation("worker-b", "idle", Some(done_b)),
                ],
                1,
            ),
            // A working pass, then a genuinely new verdict: one new notice.
            (
                240.0,
                vec![observation("worker-a", "working", Some("◆ working\n"))],
                1,
            ),
            (
                300.0,
                vec![
                    observation(
                        "worker-a",
                        "idle",
                        Some("◆ finished more\nDONE: more is complete\n❯\n"),
                    ),
                    observation("worker-b", "idle", Some(done_b)),
                ],
                2,
            ),
        ];
        for (at, observations, sent) in steps {
            let mut probe = ScriptedProbe(vec![observations]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(notifier.sent.len(), sent, "at {at}: {:?}", notifier.sent);
        }
    }

    #[test]
    fn a_finish_waits_out_a_running_turn_a_scrolled_view_and_a_failed_send() {
        let options = options();
        let mut notifier = RecordingNotifier {
            fail_attempts: 1,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        // Herdr says idle, but the footer says a turn runs: the stall rule, not a finish.
        let running = "● DONE: an earlier answer\n\n✽ Orbiting… (5m 38s)\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · esc to interrupt · ↓ to manage\n";
        // A view scrolled up shows a verdict that may be long superseded below it.
        let scrolled = scrolled_quiet().replace(
            "● Bash(python3 - \"$P\" <<'EOF'\n      import sys…)",
            "● DONE: an old verdict",
        );
        assert!(scrolled_below(&scrolled).is_some() && scrolled.contains("● DONE: an old verdict"));
        let mut probe = ScriptedProbe(vec![vec![
            observation("running", "idle", Some(running)),
            observation("scrolled", "idle", Some(&scrolled)),
            observation("finisher", "idle", Some(DONE_SCREEN)),
        ]]);
        let report = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "stalled", "{report}");
        assert_eq!(report["episodes"][1]["kind"], "child-done", "{report}");
        assert_eq!(report["episodes"].as_array().unwrap().len(), 2, "{report}");
        assert_eq!(report["child_done"][0]["sent"], false, "{report}");
        assert!(notifier.sent.is_empty());
        assert_eq!(state.pending.len(), 1, "the failed finish is kept");
        let mut probe = ScriptedProbe(vec![vec![observation(
            "finisher",
            "idle",
            Some(DONE_SCREEN),
        )]]);
        pass(&mut probe, &mut notifier, &mut state, 60.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert_eq!(
            notifier.attempts[0], notifier.attempts[1],
            "the retry reuses the message ID"
        );
        assert!(state.pending.is_empty());
    }

    #[test]
    fn a_finish_names_who_lands_next() {
        let directory = std::env::temp_dir().join(format!(
            "agentctl-agent-watch-landing-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        let queue = crate::landing_queue::path(&directory);
        crate::landing_queue::hold(&queue, "second", "first", "gate green", 0.0).unwrap();
        crate::landing_queue::hold(&queue, "third", "stuck", "", 0.0).unwrap();
        let mut options = options();
        options.landing_queue = Some(queue.clone());
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let blocked = "● BLOCKED: the schema needs a decision\n❯\n";
        let mut probe = ScriptedProbe(vec![vec![
            observation("first", "idle", Some(DONE_SCREEN)),
            observation("stuck", "idle", Some(blocked)),
        ]]);
        let report = pass(&mut probe, &mut notifier, &mut state, 10.0, &options);
        assert_eq!(
            report["child_done"][0]["next"],
            json!(["second (gate green)"]),
            "{report}"
        );
        // One digest (#3014), the urgent blocked verdict first, and the
        // holder on the finish's own line.
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        let text = &notifier.sent[0].1;
        assert!(
            text.find("- stuck:").unwrap() < text.find("- first:").unwrap(),
            "{text}"
        );
        assert!(
            text.lines().any(|line| line.starts_with("- first:")
                && line
                    .contains("Landing queue: second (gate green) waited on first and is next.")),
            "{text}"
        );
        assert!(
            text.lines()
                .filter(|line| line.starts_with("- stuck:"))
                .all(|line| !line.contains("Landing queue")),
            "{text}"
        );
        let holds = crate::landing_queue::load(&queue).unwrap().holds;
        assert!(holds[0]
            .released_by
            .as_deref()
            .is_some_and(|by| by.starts_with("first:")));
        assert_eq!(
            holds[1].released_by, None,
            "a BLOCKED finish releases nobody"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn tool_output_is_not_a_verdict_and_a_reply_states_its_verdict_first() {
        let markers = options().markers;
        let verdict = |screen: &str| verdict_line(screen, &markers);
        // A brief or a log the agent printed is tool output, not its reply.
        let claude = format!(
            "❯ go\n\n● Bash(cat brief.md)\n  ⎿  Finish with a verdict:\n     DONE: what landed\n\n● Which branch should this go on?\n\n{RULE}\n❯\u{a0}\n{RULE}\n"
        );
        assert_eq!(verdict(&claude), None);
        let muse = format!(
            "❯ go\n\n◆ Finished · Run the script · 3s · ctrl+o\n└ step 1\n  DONE: 12 steps\n\n◆ Which branch should this go on?\n\n{RULE}\n❯\n{RULE}\n"
        );
        assert_eq!(verdict(&muse), None);
        // Within a block the first marker is the verdict; across blocks the last block's.
        let mixed = "● BLOCKED: the owner must choose\n\n  DONE: the tests written so far\n❯\n";
        assert_eq!(
            verdict(mixed).as_deref(),
            Some("BLOCKED: the owner must choose")
        );
        let later = "● BLOCKED: waiting on the gate\n\n● Bash(make validate)\n  ⎿  DONE: not this\n\n● DONE: landed abc123\n  BLOCKED: none\n❯\n";
        assert_eq!(verdict(later).as_deref(), Some("DONE: landed abc123"));
        // A rewrapped verdict line is the same turn; a different one is not.
        assert_eq!(
            verdict_turn(
                "DONE: #509 agentctl-child-done-notice landed as abc1234 with the gate green"
            ),
            verdict_turn("DONE: #509 agentctl-child-done-notice landed as abc1234 with the")
        );
        assert_ne!(verdict_turn("DONE: one"), verdict_turn("DONE: two"));
    }

    #[test]
    fn a_running_turn_anywhere_near_the_bottom_holds_back_a_finish() {
        let options = options();
        let running = [
            "● DONE: an earlier answer\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 2 shells · esc to interrupt · ↓ to manage\n".to_owned(),
            format!("◆ DONE: an earlier answer\n\n◇ Calling tools (30s · esc to interrupt)\n\n{RULE}\n❯\n{RULE}\n  model · xhigh\n"),
        ];
        for screen in &running {
            assert!(turn_running(screen), "{screen}");
            let found = classify(
                &observation("worker", "idle", Some(screen)),
                &options,
                &AgentMemory::default(),
                0.0,
            );
            assert_eq!(
                found.map(|finding| finding.kind),
                Some(EpisodeKind::Stalled),
                "{screen}"
            );
        }
        assert!(!turn_running(
            "● I will press esc to interrupt it later.\n❯\n"
        ));
        assert!(!turn_running(QUIET_FOOTER));
    }

    #[test]
    fn a_finish_keeps_the_pass_ok_and_is_forgotten_an_hour_after_its_agent_left() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut probe = ScriptedProbe(vec![
            vec![observation("finisher", "idle", Some(DONE_SCREEN))],
            vec![],
            vec![],
        ]);
        let report = pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert_eq!(report["episodes"][0]["reported"], true, "{report}");
        assert_eq!(report["ok"], true, "{report}");
        pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert!(
            state.agents.contains_key("finisher"),
            "an absent pass keeps it"
        );
        pass(&mut probe, &mut notifier, &mut state, 3700.0, &options);
        assert!(!state.agents.contains_key("finisher"), "{:?}", state.agents);
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn a_hold_is_released_only_when_its_notice_is_queued() {
        let directory = std::env::temp_dir().join(format!(
            "agentctl-agent-watch-release-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        let queue = crate::landing_queue::path(&directory);
        crate::landing_queue::hold(&queue, "second", "first", "", 0.0).unwrap();
        let mut options = options();
        options.landing_queue = Some(queue.clone());
        let mut notifier = RecordingNotifier {
            fail_attempts: 1,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let mut probe = ScriptedProbe(vec![
            vec![observation("first", "idle", Some(DONE_SCREEN))],
            vec![observation("first", "working", Some("◆ back at work\n"))],
        ]);
        pass(&mut probe, &mut notifier, &mut state, 10.0, &options);
        assert!(notifier.sent.is_empty());
        assert_eq!(
            crate::landing_queue::waiting_on(&queue, "first")
                .unwrap()
                .len(),
            1
        );
        // Back at work before the retry: the notice is withdrawn and the hold still waits.
        pass(&mut probe, &mut notifier, &mut state, 70.0, &options);
        assert!(state.pending.is_empty());
        assert_eq!(
            crate::landing_queue::waiting_on(&queue, "first")
                .unwrap()
                .len(),
            1
        );
        let finish = "● DONE: the real landing\n❯\n";
        let mut probe = ScriptedProbe(vec![vec![observation("first", "idle", Some(finish))]]);
        pass(&mut probe, &mut notifier, &mut state, 130.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert!(notifier.sent[0]
            .1
            .contains("Landing queue: second waited on first"));
        assert!(crate::landing_queue::waiting_on(&queue, "first")
            .unwrap()
            .is_empty());
        let _ = fs::remove_dir_all(&directory);
    }

    // ---- #669 watch-notice-delivery: delivery accounting, retries, routing -----------------

    #[test]
    fn a_notice_counts_as_reported_only_once_queued_and_a_failed_send_backs_off() {
        let options = options();
        let rounds = (0..8)
            .map(|_| vec![observation("worker", "idle", Some(PROMPT_SCREEN))])
            .collect();
        let mut probe = ScriptedProbe(rounds);
        let mut notifier = RecordingNotifier {
            fail_attempts: 3,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let failed = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.attempts.len(), 1, "{failed}");
        assert_eq!(
            failed["episodes"][0]["reported"], false,
            "a failed send is not a report: {failed}"
        );
        assert_eq!(failed["episodes"][0]["owed"], true, "{failed}");
        assert_eq!(failed["notice"]["retry_in_seconds"], 60.0, "{failed}");
        assert!(!state.agents["worker"].episode.as_ref().unwrap().notified);
        // Each further failure doubles the wait: tries at 360 and 480, then 720.
        for (at, attempts) in [(330.0, 1), (360.0, 2), (420.0, 2), (480.0, 3), (700.0, 3)] {
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            assert_eq!(notifier.attempts.len(), attempts, "at {at}: {report}");
            assert_eq!(
                report["episodes"][0]["reported"], false,
                "at {at}: {report}"
            );
        }
        let delivered = pass(&mut probe, &mut notifier, &mut state, 720.0, &options);
        assert_eq!(notifier.sent.len(), 1, "{delivered}");
        assert_eq!(delivered["notice"]["failures_before"], 3, "{delivered}");
        assert!(notifier
            .attempts
            .iter()
            .all(|id| *id == notifier.attempts[0]));
        assert_eq!(delivered["episodes"][0]["reported"], true, "{delivered}");
        assert_eq!(delivered["episodes"][0]["owed"], false, "{delivered}");
        assert!(state.pending.is_empty() && state.batches.is_empty());
        pass(&mut probe, &mut notifier, &mut state, 780.0, &options);
        assert_eq!(
            notifier.attempts.len(),
            4,
            "a delivered episode is not reported again"
        );
    }

    #[test]
    fn a_batch_that_cannot_be_delivered_holds_up_no_later_notice() {
        let options = options();
        let one = || observation("one", "idle", Some(PROMPT_SCREEN));
        let two = || observation("two", "idle", Some(PROMPT_SCREEN));
        let mut probe = ScriptedProbe(vec![
            vec![one()],
            vec![one()],
            vec![one(), two()],
            vec![one(), two()],
        ]);
        let mut notifier = RecordingNotifier {
            fail_containing: vec!["- one:".to_owned()],
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(state.batches.len(), 1, "the failed batch is kept");
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        // `two` came due at 660, while `one`'s batch still could not be delivered.
        let report = pass(&mut probe, &mut notifier, &mut state, 660.0, &options);
        assert_eq!(notifier.sent.len(), 1, "{report}");
        let (to, text, _) = &notifier.sent[0];
        assert_eq!(to, "coordinator");
        assert!(
            text.contains("- two:") && !text.contains("- one:"),
            "{text}"
        );
        let rows = report["episodes"].as_array().unwrap();
        let row = |name: &str| {
            rows.iter()
                .find(|row| row["agent"] == name)
                .unwrap()
                .clone()
        };
        assert_eq!(row("two")["reported"], true, "{report}");
        assert_eq!(row("one")["reported"], false, "{report}");
        assert_eq!(row("one")["owed"], true, "{report}");
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.batches.len(), 1);
    }

    #[test]
    fn a_manager_that_cannot_read_a_notice_passes_it_up_the_chain() {
        // worker -> lieutenant -> captain -> the coordinator. Returns who heard about `worker`.
        let route = |lieutenant: &str, captain: &str| -> String {
            let mut options = options();
            options.idle = Duration::from_secs(60);
            let round = || {
                vec![
                    Observation {
                        recipient: Some("lieutenant".to_owned()),
                        ..observation("worker", "idle", Some(PROMPT_SCREEN))
                    },
                    Observation {
                        recipient: Some("captain".to_owned()),
                        ..observation("lieutenant", "idle", Some(lieutenant))
                    },
                    observation(
                        "captain",
                        if captain == PROMPT_SCREEN {
                            "idle"
                        } else {
                            "working"
                        },
                        Some(captain),
                    ),
                ]
            };
            let mut probe = ScriptedProbe(vec![round(), round()]);
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
            let report = pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
            let heard: Vec<&String> = notifier
                .sent
                .iter()
                .filter(|(_, text, _)| text.contains("- worker:"))
                .map(|(to, ..)| to)
                .collect();
            assert_eq!(heard.len(), 1, "{report}");
            heard[0].clone()
        };
        let working = "◆ dispatching the workers\n";
        assert_eq!(
            route(working, working),
            "lieutenant",
            "a working manager hears"
        );
        assert_eq!(
            route(IDLE_SCREEN, working),
            "lieutenant",
            "a manager idle without a verdict may be waiting on the worker"
        );
        assert_eq!(
            route(DONE_SCREEN, working),
            "lieutenant",
            "a manager that ended its turn with a verdict may be waiting on the worker too"
        );
        assert_eq!(
            route(PROMPT_SCREEN, working),
            "captain",
            "a manager stuck at a prompt cannot read the notice"
        );
        assert_eq!(
            route(PROMPT_SCREEN, PROMPT_SCREEN),
            "coordinator",
            "past every manager that cannot read it, the coordinator"
        );
    }

    #[test]
    fn an_owed_notice_is_not_owed_twice_when_its_episode_clock_moves() {
        let mut options = options();
        options.idle = Duration::from_secs(60);
        options.min_notice_interval = Duration::from_secs(600);
        let moved = "◆ finished the thing, and said a little more\n❯\n";
        let mut probe = ScriptedProbe(vec![
            vec![observation("asker", "idle", Some(PROMPT_SCREEN))],
            vec![
                observation("asker", "idle", Some(PROMPT_SCREEN)),
                observation("idler", "idle", Some(IDLE_SCREEN)),
            ],
            vec![
                observation("asker", "idle", Some(PROMPT_SCREEN)),
                observation("idler", "idle", Some(IDLE_SCREEN)),
            ],
            vec![
                observation("asker", "idle", Some(PROMPT_SCREEN)),
                observation("idler", "idle", Some(moved)),
            ],
            vec![
                observation("asker", "idle", Some(PROMPT_SCREEN)),
                observation("idler", "idle", Some(moved)),
            ],
            vec![
                observation("asker", "idle", Some(PROMPT_SCREEN)),
                observation("idler", "idle", Some(moved)),
            ],
            vec![
                observation("asker", "idle", Some(PROMPT_SCREEN)),
                observation("idler", "idle", Some(moved)),
            ],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // `asker` is sent at 300, which opens the rate-limit window to 900.
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        // `idler` comes due at 360 and waits; its screen moves at 420, so its clock moves, and
        // it comes due again at 480, all inside the window.
        pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 420.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 480.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert_eq!(state.pending.len(), 1, "{:?}", state.pending);
        pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(notifier.sent.len(), 2);
        assert_eq!(
            notifier.sent[1].1.matches("- idler:").count(),
            1,
            "{}",
            notifier.sent[1].1
        );
    }

    #[test]
    fn a_batch_in_flight_in_an_older_state_file_is_retried_under_its_id() {
        let options = options();
        let state_json = json!({
            "agents": {"worker": {"episode": {"kind": "approval-prompt", "since": 0.0, "notified": true},
                                  "screen_hash": 0, "screen_changed_at": 0.0}},
            "pending": [{"agent": "worker", "kind": "approval-prompt", "since": 0.0,
                         "detail": "Would you like to run the following command?"}],
            "inflight": {"message_id": "agent-watch-0123456789abcdef", "keys": ["worker:approval-prompt:0"]},
            "last_notice_at": null,
        });
        let mut state: WatchState = serde_json::from_value(state_json).unwrap();
        let mut probe = ScriptedProbe(vec![vec![observation(
            "worker",
            "idle",
            Some(PROMPT_SCREEN),
        )]]);
        let mut notifier = RecordingNotifier::default();
        pass(&mut probe, &mut notifier, &mut state, 400.0, &options);
        assert_eq!(
            notifier.attempts,
            vec!["agent-watch-0123456789abcdef".to_owned()]
        );
        assert!(state.pending.is_empty() && state.batches.is_empty() && state.inflight.is_none());
        let saved = serde_json::to_value(&state).unwrap();
        assert!(saved.get("inflight").is_none(), "{saved}");
    }

    #[test]
    fn a_recipient_that_is_down_collects_later_notices_into_one_batch() {
        let options = options();
        let names = ["a", "b", "c", "d"];
        // Agent N first shows its prompt at pass N, so one more comes due every pass.
        let rounds: Vec<Vec<Observation>> = (0..40)
            .map(|index| {
                names
                    .iter()
                    .take((index + 1).min(names.len()))
                    .map(|name| observation(name, "idle", Some(PROMPT_SCREEN)))
                    .collect()
            })
            .collect();
        let mut probe = ScriptedProbe(rounds);
        let mut notifier = RecordingNotifier {
            fail_attempts: usize::MAX,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        for index in 0..4 {
            pass(
                &mut probe,
                &mut notifier,
                &mut state,
                300.0 * index as f64,
                &options,
            );
        }
        for index in 4..8 {
            pass(
                &mut probe,
                &mut notifier,
                &mut state,
                300.0 * index as f64,
                &options,
            );
            assert!(
                state.batches.len() <= BATCHES_PER_RECIPIENT,
                "{:?}",
                state.batches
            );
        }
        // The recipient recovers: each batch arrives once its backoff is over, and the
        // notices held back meanwhile go out together.
        notifier.fail_attempts = 0;
        for index in 8..30 {
            pass(
                &mut probe,
                &mut notifier,
                &mut state,
                300.0 * index as f64,
                &options,
            );
        }
        assert!(
            notifier.sent.len() <= BATCHES_PER_RECIPIENT + 1,
            "{:?}",
            notifier.sent
        );
        for name in names {
            let told = notifier
                .sent
                .iter()
                .filter(|(_, text, _)| text.contains(&format!("- {name}:")))
                .count();
            assert_eq!(told, 1, "{name}: {:?}", notifier.sent);
        }
        assert!(state.pending.is_empty() && state.batches.is_empty());
    }

    #[test]
    fn a_batch_whose_queue_id_never_delivers_moves_to_a_fresh_one() {
        let options = options();
        let rounds = (0..8)
            .map(|_| vec![observation("worker", "idle", Some(PROMPT_SCREEN))])
            .collect();
        let mut probe = ScriptedProbe(rounds);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // The first ID is stuck in the recipient's queue; any other ID is accepted.
        let stuck = batch_id(&["worker:approval-prompt:0".to_owned()], None, 0);
        struct StuckId<'a>(&'a mut RecordingNotifier, String);
        impl Notifier for StuckId<'_> {
            fn notify(&mut self, to: &str, text: &str, message_id: &str) -> Result<String> {
                if message_id == self.1 {
                    self.0.attempts.push(message_id.to_owned());
                    return Err(fail("the notice is still in flight; will recheck"));
                }
                self.0.notify(to, text, message_id)
            }
        }
        let mut wrapped = StuckId(&mut notifier, stuck.clone());
        // Failures at 300, 360, 480 and 720; the next try, at 1200, uses a fresh ID.
        for at in [300.0, 360.0, 480.0, 720.0, 1_200.0] {
            watch_agents_once(&mut probe, &mut wrapped, &mut state, at, &options);
        }
        assert_eq!(
            notifier.attempts[..4],
            [stuck.clone(), stuck.clone(), stuck.clone(), stuck.clone()]
        );
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.attempts);
        assert_ne!(notifier.sent[0].2, stuck);
        assert!(state.pending.is_empty() && state.batches.is_empty());
        assert!(state.agents["worker"].episode.as_ref().unwrap().notified);
    }

    #[test]
    fn a_check_only_pass_keeps_an_older_state_files_batch() {
        let mut options = options();
        options.check_only = true;
        let mut state: WatchState = serde_json::from_value(json!({
            "agents": {},
            "pending": [{"agent": "worker", "kind": "approval-prompt", "since": 0.0, "detail": "x"}],
            "inflight": {"message_id": "agent-watch-0123456789abcdef", "keys": ["worker:approval-prompt:0"]},
            "last_notice_at": null,
        }))
        .unwrap();
        let mut probe = ScriptedProbe(vec![vec![]]);
        let mut notifier = RecordingNotifier::default();
        pass(&mut probe, &mut notifier, &mut state, 400.0, &options);
        assert!(notifier.attempts.is_empty());
        assert_eq!(state.batches.len(), 1);
        assert_eq!(state.batches[0].message_id, "agent-watch-0123456789abcdef");
    }

    #[test]
    fn a_late_delivered_finish_is_remembered_an_hour_from_its_delivery() {
        let options = options();
        let mut notifier = RecordingNotifier {
            fail_attempts: 6,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        let finished = || vec![observation("finisher", "idle", Some(DONE_SCREEN))];
        // Fails at 0, 60, 180, 420, 900 and 1860; delivered at 3660.
        for at in [0.0, 60.0, 180.0, 420.0, 900.0, 1_860.0, 3_660.0] {
            let mut probe = ScriptedProbe(vec![finished()]);
            pass(&mut probe, &mut notifier, &mut state, at, &options);
        }
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.attempts);
        // Absent for a pass soon after, more than an hour after it finished: still remembered,
        // so its return is not a second finish.
        pass(
            &mut ScriptedProbe(vec![vec![]]),
            &mut notifier,
            &mut state,
            3_720.0,
            &options,
        );
        assert!(state.agents.contains_key("finisher"));
        pass(
            &mut ScriptedProbe(vec![finished()]),
            &mut notifier,
            &mut state,
            3_780.0,
            &options,
        );
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn log_lines_open_with_the_utc_time() {
        let at = UNIX_EPOCH + Duration::from_millis(1_793_208_360_500);
        assert_eq!(log_stamp(at), "2026-10-28T17:26:00Z");
    }

    // ---- #675 watch-blocked-fast-alerts: a blocked agent is news at once -------------------

    #[test]
    fn a_blocked_agent_is_reported_past_the_rate_limit() {
        let mut options = options();
        options.approval = Duration::ZERO;
        options.idle = Duration::from_secs(300);
        options.min_notice_interval = Duration::from_secs(3600);
        let refused = include_str!("../testdata/stuck/claude-safety.txt");
        let idler = || observation("idler", "idle", Some(IDLE_SCREEN));
        let late = || observation("late-idler", "idle", Some(IDLE_SCREEN));
        let asker = || observation("asker", "idle", Some(PROMPT_SCREEN));
        let refusal = || observation("refused", "idle", Some(refused));
        let mut probe = ScriptedProbe(vec![
            vec![idler()],
            vec![idler()],
            vec![idler(), asker(), late()],
            vec![idler(), asker(), late(), refusal()],
            vec![idler(), asker(), late(), refusal()],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // `idler` is sent at 300, which opens an hour's rate-limit window.
        pass(&mut probe, &mut notifier, &mut state, 300.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        // A prompt is reported in the pass that first sees it, inside the window.
        let asked = pass(&mut probe, &mut notifier, &mut state, 360.0, &options);
        assert_eq!(notifier.sent.len(), 2, "{asked}");
        assert!(
            notifier.sent[1].1.contains("- asker:"),
            "{}",
            notifier.sent[1].1
        );
        // So is a guardrail refusal.
        let refusal = pass(&mut probe, &mut notifier, &mut state, 420.0, &options);
        assert_eq!(notifier.sent.len(), 3, "{refusal}");
        assert!(
            notifier.sent[2].1.contains("- refused:"),
            "{}",
            notifier.sent[2].1
        );
        // Idleness still waits out the window: `late-idler` came due at 660.
        let held = pass(&mut probe, &mut notifier, &mut state, 780.0, &options);
        assert_eq!(held["notice"]["reason"], "rate limited", "{held}");
        assert_eq!(notifier.sent.len(), 3);
    }

    /// A probe for the quick check: scripted full passes, and scripted visible rows between them.
    /// `harness` is what every record says (#2436), set at each construction
    /// so an unnamed pane cannot pass the peer gate by accident.
    struct QuickProbe {
        passes: Vec<Vec<Observation>>,
        visible: Vec<Vec<(String, String)>>,
        harness: Option<String>,
    }

    impl Probe for QuickProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(if self.passes.is_empty() {
                Vec::new()
            } else {
                self.passes.remove(0)
            })
        }
        fn visible_screens(&mut self) -> Vec<(String, String)> {
            if self.visible.is_empty() {
                Vec::new()
            } else {
                self.visible.remove(0)
            }
        }
        fn agent_harness(&self, _agent: &str) -> Option<String> {
            self.harness.clone()
        }
    }

    #[test]
    fn the_quick_check_reports_a_prompt_between_passes_and_leaves_other_clocks_alone() {
        let mut options = options();
        options.approval = Duration::ZERO;
        options.interval = Duration::from_secs(900);
        options.blocked_check = Duration::from_secs(60);
        options.min_notice_interval = Duration::from_secs(3600);
        let building = "◆ building the thing\n";
        let worker = |screen: &str| Observation {
            recipient: Some("lieutenant".to_owned()),
            ..observation("worker", "working", Some(screen))
        };
        let lieutenant = || observation("lieutenant", "working", Some("◆ dispatching\n"));
        let idler = || observation("idler", "idle", Some(IDLE_SCREEN));
        let mut probe = QuickProbe {
            passes: vec![
                vec![worker(building), lieutenant(), idler()],
                vec![worker(PROMPT_SCREEN), lieutenant(), idler()],
            ],
            visible: vec![
                vec![
                    ("worker".to_owned(), PROMPT_SCREEN.to_owned()),
                    ("idler".to_owned(), IDLE_SCREEN.to_owned()),
                ],
                vec![("worker".to_owned(), PROMPT_SCREEN.to_owned())],
            ],
            harness: Some("claude".to_owned()),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert!(notifier.sent.is_empty());
        let quick = check_blocked(&mut probe, &mut notifier, &mut state, 60.0, &options)
            .expect("the prompt is found");
        assert_eq!(quick["found"][0]["agent"], "worker", "{quick}");
        assert_eq!(
            quick["found"].as_array().unwrap().len(),
            1,
            "an idle screen is not blocked"
        );
        assert_eq!(notifier.sent.len(), 1, "{quick}");
        assert_eq!(notifier.sent[0].0, "lieutenant", "the last pass's route");
        assert!(notifier.sent[0].1.contains("- worker:"));
        let memory = &state.agents["worker"];
        assert_eq!(
            memory.screen_changed_at, 0.0,
            "the screen clock is the full pass's"
        );
        let episode = memory.episode.as_ref().unwrap();
        assert!(episode.notified && episode.since == 60.0);
        assert!(
            state.agents["idler"].episode.as_ref().map(|e| e.kind)
                != Some(EpisodeKind::ApprovalPrompt)
        );
        // The same prompt again is nothing new.
        assert!(check_blocked(&mut probe, &mut notifier, &mut state, 120.0, &options).is_none());
        // The next full pass finds the episode begun and reported.
        let full = watch_agents_once(&mut probe, &mut notifier, &mut state, 900.0, &options);
        let told = notifier
            .sent
            .iter()
            .filter(|(_, text, _)| text.contains("- worker:"))
            .count();
        assert_eq!(told, 1, "{full}");
        let row = full["episodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent"] == "worker")
            .unwrap()
            .clone();
        assert_eq!(row["since"], 60.0, "{row}");
        assert_eq!(row["reported"], true, "{row}");
    }

    #[test]
    fn the_quick_check_reports_a_peer_approval_dialog_as_waiting_for_a_human() {
        // #974 muse-peer-approval-prompt: the dialog is reported on the quick check, by
        // name and with its choices, focused or not; it is never answered.
        let peer = include_str!("../testdata/muse-busy/muse-peer-approval.txt");
        let peer_focused = include_str!("../testdata/muse-busy/muse-peer-approval-focused.txt");
        for screen in [peer, peer_focused] {
            let (kind, detail) =
                blocked_finding(screen, Some("muse")).expect("the dialog is blocked");
            assert_eq!(kind, EpisodeKind::ApprovalPrompt);
            assert!(detail.contains("Message from coordinator"), "{detail}");
            assert!(detail.contains("Allow once"), "{detail}");
            assert!(detail.contains("Block"), "{detail}");

            let mut options = options();
            options.approval = Duration::ZERO;
            options.interval = Duration::from_secs(900);
            options.blocked_check = Duration::from_secs(60);
            options.min_notice_interval = Duration::from_secs(3600);
            let worker = |screen: &str| Observation {
                recipient: Some("lieutenant".to_owned()),
                harness: Some("muse".to_owned()),
                ..observation("worker", "working", Some(screen))
            };
            let mut probe = QuickProbe {
                passes: vec![vec![worker("◆ building the thing\n")]],
                visible: vec![vec![("worker".to_owned(), screen.to_owned())]],
                harness: Some("muse".to_owned()),
            };
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
            assert!(notifier.sent.is_empty());
            let quick = check_blocked(&mut probe, &mut notifier, &mut state, 60.0, &options)
                .expect("the dialog is found between passes");
            assert_eq!(quick["found"][0]["kind"], "approval-prompt", "{quick}");
            assert_eq!(notifier.sent.len(), 1, "{quick}");
            assert!(
                notifier.sent[0].1.contains("Message from coordinator"),
                "{}",
                notifier.sent[0].1
            );
        }
        // Merely quoting the dialog far above the prompt window is not the dialog.
        let quoted = format!("{peer}{}", "\n◆ later work on other things".repeat(15));
        assert!(blocked_finding(&quoted, Some("muse")).is_none());
        assert!(blocked_finding(IDLE_SCREEN, Some("muse")).is_none());
    }

    #[test]
    fn the_quick_check_never_reports_a_claude_pane_at_the_muse_peer_dialog() {
        // #2436: the harness comes from the record. The quote's shape
        // alone would fail, so the recorded Muse dialog drawn on a
        // Claude record is the leg that proves the gate: no approval
        // prompt, and nothing sent, either way.
        let quote = include_str!("../tests/fixtures/tui/claude-quoting-muse-peer.txt");
        let peer = include_str!("../testdata/muse-busy/muse-peer-approval.txt");
        let peer_focused = include_str!("../testdata/muse-busy/muse-peer-approval-focused.txt");
        for screen in [quote, peer, peer_focused] {
            let mut options = options();
            options.approval = Duration::ZERO;
            options.interval = Duration::from_secs(900);
            options.blocked_check = Duration::from_secs(60);
            options.min_notice_interval = Duration::from_secs(3600);
            let worker = Observation {
                recipient: Some("lieutenant".to_owned()),
                harness: Some("claude".to_owned()),
                ..observation("worker", "working", Some("● building the thing\n"))
            };
            let mut probe = QuickProbe {
                passes: vec![vec![worker]],
                visible: vec![vec![("worker".to_owned(), screen.to_owned())]],
                harness: Some("claude".to_owned()),
            };
            let mut notifier = RecordingNotifier::default();
            let mut state = WatchState::default();
            watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
            assert!(notifier.sent.is_empty());
            assert!(
                check_blocked(&mut probe, &mut notifier, &mut state, 60.0, &options).is_none(),
                "{screen}"
            );
            assert!(notifier.sent.is_empty(), "{:?}", notifier.sent);
            assert!(
                state.agents["worker"]
                    .episode
                    .as_ref()
                    .map(|episode| episode.kind)
                    != Some(EpisodeKind::ApprovalPrompt)
            );
        }
    }

    #[test]
    fn with_a_threshold_the_quick_check_starts_the_clock_and_sends_when_due() {
        let mut options = options();
        options.approval = Duration::from_secs(300);
        let prompt = || vec![("worker".to_owned(), PROMPT_SCREEN.to_owned())];
        let mut probe = QuickProbe {
            passes: vec![vec![observation("worker", "working", Some("◆ building\n"))]],
            visible: vec![prompt(), prompt(), prompt(), prompt()],
            harness: Some("claude".to_owned()),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let quick = check_blocked(&mut probe, &mut notifier, &mut state, 60.0, &options).unwrap();
        assert_eq!(quick["found"][0]["due"], false, "{quick}");
        assert!(notifier.sent.is_empty() && state.pending.is_empty());
        assert!(check_blocked(&mut probe, &mut notifier, &mut state, 300.0, &options).is_none());
        // Due 300 s after the quick check first saw it, without waiting for a full pass.
        check_blocked(&mut probe, &mut notifier, &mut state, 360.0, &options).unwrap();
        assert_eq!(notifier.sent.len(), 1);
        assert!(check_blocked(&mut probe, &mut notifier, &mut state, 420.0, &options).is_none());
        assert_eq!(notifier.sent.len(), 1);
    }

    #[test]
    fn the_quick_check_never_replaces_what_a_full_pass_read_further_up() {
        let mut options = options();
        options.approval = Duration::ZERO;
        let unsafe_command = include_str!("../testdata/stuck/claude-unsafe.txt");
        let mut probe = QuickProbe {
            passes: vec![vec![observation("worker", "idle", Some(unsafe_command))]],
            visible: vec![vec![("worker".to_owned(), PROMPT_SCREEN.to_owned())]],
            harness: Some("claude".to_owned()),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let kind = state.agents["worker"].episode.as_ref().unwrap().kind;
        assert!(matches!(kind, EpisodeKind::Stuck(_)), "{kind:?}");
        let sent = notifier.sent.len();
        assert!(check_blocked(&mut probe, &mut notifier, &mut state, 60.0, &options).is_none());
        assert_eq!(state.agents["worker"].episode.as_ref().unwrap().kind, kind);
        assert_eq!(notifier.sent.len(), sent);
    }

    #[test]
    fn a_prompt_that_comes_and_goes_passes_the_rate_limit_once_per_window() {
        let mut options = options();
        options.approval = Duration::ZERO;
        options.min_notice_interval = Duration::from_secs(600);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut sent_at = Vec::new();
        for step in 0..12 {
            let at = 60.0 * f64::from(step);
            let screen = if step % 2 == 0 {
                PROMPT_SCREEN
            } else {
                "◆ approved, working\n"
            };
            let status = if step % 2 == 0 { "idle" } else { "working" };
            let mut probe = ScriptedProbe(vec![vec![observation("worker", status, Some(screen))]]);
            let before = notifier.sent.len();
            pass(&mut probe, &mut notifier, &mut state, at, &options);
            if notifier.sent.len() > before {
                sent_at.push(at);
            }
        }
        // At 0, then nothing inside the window (each later prompt was withdrawn when answered),
        // then again once the window is over.
        assert_eq!(sent_at, vec![0.0, 600.0], "{:?}", notifier.sent);
    }

    /// A probe whose quick check takes ten seconds of its clock.
    struct SlowProbe<'a>(&'a SteppedClock);

    impl Probe for SlowProbe<'_> {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(Vec::new())
        }
        fn visible_screens(&mut self) -> Vec<(String, String)> {
            self.0.now.set(self.0.now.get() + 10.0);
            Vec::new()
        }
    }

    #[test]
    fn the_time_quick_checks_take_does_not_push_the_next_pass_back() {
        let mut options = options();
        options.interval = Duration::from_secs(900);
        options.blocked_check = Duration::from_secs(60);
        let clock = SteppedClock {
            now: std::cell::Cell::new(0.0),
            slept: std::cell::RefCell::new(Vec::new()),
        };
        let mut probe = SlowProbe(&clock);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let checks = between_passes(
            &mut probe,
            &mut notifier,
            &clock,
            &mut state,
            None,
            &options,
        );
        assert_eq!(checks, 12);
        assert_eq!(clock.now(), 900.0);
    }

    /// A clock that only moves when slept on, and remembers each sleep.
    struct SteppedClock {
        now: std::cell::Cell<f64>,
        slept: std::cell::RefCell<Vec<u64>>,
    }

    impl Clock for SteppedClock {
        fn now(&self) -> f64 {
            self.now.get()
        }
        fn sleep(&self, duration: Duration) {
            self.slept.borrow_mut().push(duration.as_secs());
            self.now.set(self.now.get() + duration.as_secs_f64());
        }
    }

    #[test]
    fn quick_checks_run_between_full_passes_and_only_when_shorter_than_the_interval() {
        let mut options = options();
        options.interval = Duration::from_secs(900);
        options.blocked_check = Duration::from_secs(60);
        let clock = SteppedClock {
            now: std::cell::Cell::new(0.0),
            slept: std::cell::RefCell::new(Vec::new()),
        };
        let mut probe = QuickProbe {
            passes: Vec::new(),
            visible: Vec::new(),
            harness: Some("claude".to_owned()),
        };
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let mut wait = |options: &WatchAgentsOptions| {
            clock.slept.borrow_mut().clear();
            let checks =
                between_passes(&mut probe, &mut notifier, &clock, &mut state, None, options);
            (checks, clock.slept.borrow().clone())
        };
        let (checks, slept) = wait(&options);
        assert_eq!(checks, 14);
        assert_eq!(slept.iter().sum::<u64>(), 900, "{slept:?}");
        options.blocked_check = Duration::from_secs(900);
        assert_eq!(
            wait(&options),
            (0, vec![900]),
            "not shorter than the interval: off"
        );
        options.blocked_check = Duration::ZERO;
        assert_eq!(wait(&options), (0, vec![900]), "zero: off");
        options.blocked_check = Duration::from_secs(60);
        options.check_only = true;
        assert_eq!(
            wait(&options),
            (0, vec![900]),
            "a check-only watcher sends nothing between passes"
        );
    }

    #[test]
    fn the_blocked_pattern_table_is_shared() {
        let refused = include_str!("../testdata/stuck/claude-safety.txt");
        assert_eq!(
            blocked_finding(PROMPT_SCREEN, None).map(|(kind, _)| kind),
            Some(EpisodeKind::ApprovalPrompt)
        );
        assert!(blocked_finding(refused, None).is_some_and(|(kind, _)| kind.is_blocked()));
        assert!(blocked_finding(IDLE_SCREEN, None).is_none());
        assert!(!EpisodeKind::Stuck(crate::stuck::StuckCause::ApiRateLimit).is_blocked());
    }

    #[test]
    fn the_muse_peer_dialog_needs_its_live_bottom_shape() {
        // #2436 agentctl-peer-detector-harness-gate: the words of the
        // dialog are not the dialog. It stands where the editor would
        // be, its choices are its own numbered rows, and below them
        // only Muse's hints, closing rule, known terminals panel and
        // status line.
        let peer = include_str!("../testdata/muse-busy/muse-peer-approval.txt");
        let focused = include_str!("../testdata/muse-busy/muse-peer-approval-focused.txt");
        for screen in [peer, focused] {
            assert_eq!(
                peer_approval_prompt_line(screen).as_deref(),
                Some(
                    "Message from coordinator (choices: Allow once / Reject once / \
                     Allow for this session / Block)"
                )
            );
        }
        // The peer message itself is free text: one quoting the command
        // form's heading is still the peer dialog, and no refusal is
        // recognised on it.
        let quoting_command = peer.replace(
            "  \"The gate queue moved; may I re-run your shard on the new base?\"",
            "  \"Would you like to run the following command?\"",
        );
        assert_ne!(quoting_command, peer);
        assert!(peer_approval_prompt_line(&quoting_command).is_some());
        assert!(crate::harness_tui::permission_denial(Some("muse"), &quoting_command).is_none());

        let tail = "────────────\n  model · xhigh · /work/project\n";
        let dialog = |heading: &str, menu: &str, tail: &str| {
            format!("{heading}\n\n  \"please reply\"\n\n{menu}\n{tail}")
        };
        let shape = |menu: &str| dialog("Message from coordinator", menu, tail);
        let menu = "  1. Allow once\n  2. Reject once";
        // A partial screen keeps its liveness: two or three contiguous
        // known rows, no cursor needed, and the detail names only the
        // rows seen. Case, a known hint and no status row (#2421) pass.
        assert_eq!(
            peer_approval_prompt_line(&shape("  2. Reject once\n  3. Allow for this session"))
                .as_deref(),
            Some("Message from coordinator (choices: Reject once / Allow for this session)")
        );
        assert!(peer_approval_prompt_line(&shape(
            "  2. Reject once\n  3. Allow for this session\n  4. Block"
        ))
        .is_some());
        assert_eq!(
            peer_approval_prompt_line(&dialog(
                "message from coordinator",
                "⟩ 1. allow ONCE\n  2. reject once",
                "\n↑/↓ to navigate · Enter to select\n────────────\n",
            ))
            .as_deref(),
            Some("message from coordinator (choices: Allow once / Reject once)")
        );
        for (name, screen) in [
            (
                "one-line choice list",
                shape("  1. Allow once / Reject once / Allow for this session / Block"),
            ),
            ("one row", shape("  1. Allow once")),
            ("wrong number", shape("  2. Allow once\n  3. Reject once")),
            (
                "wrong text",
                shape("  1. Allow once\n  2. Reject once please"),
            ),
            ("duplicate row", shape("  1. Allow once\n  1. Allow once")),
            ("out of order", shape("  2. Reject once\n  1. Allow once")),
            (
                "a gap in the numbers",
                shape("  1. Allow once\n  3. Allow for this session"),
            ),
            (
                "quoted rows touching the menu",
                shape(&format!("{menu}\n{menu}")),
            ),
            ("two cursors", shape("⟩ 1. Allow once\n⟩ 2. Reject once")),
            (
                "Blocked is not Block",
                shape("  3. Allow for this session\n  4. Blocked"),
            ),
            (
                "heading below the menu",
                dialog(
                    "",
                    menu,
                    "────────────\n  Message from coordinator · xhigh\n",
                ),
            ),
            (
                "doc-comment heading",
                dialog("  /// a `Message from <peer>` heading", menu, tail),
            ),
            (
                "no closing rule",
                dialog("Message from coordinator", menu, "  model · xhigh\n"),
            ),
            (
                "unknown hint",
                dialog(
                    "Message from coordinator",
                    menu,
                    "\npress q to quit\n────────────\n  model · xhigh\n",
                ),
            ),
            (
                "a status row with no separator",
                dialog(
                    "Message from coordinator",
                    menu,
                    "────────────\n  model xhigh\n",
                ),
            ),
            (
                "text after the status",
                format!("{}◆ later work\n", shape(menu)),
            ),
        ] {
            assert!(
                peer_approval_prompt_line(&screen).is_none(),
                "{name}:\n{screen}"
            );
        }

        // The recorded dialog quoted just above an idle editor, well
        // inside the prompt window: the editor is drawn, so no peer
        // dialog stands in its place.
        let idle = include_str!("../testdata/muse-busy/muse-idle.txt");
        let rows: Vec<&str> = peer.lines().collect();
        let start = rows
            .iter()
            .position(|row| row.starts_with("Message from "))
            .unwrap();
        let end = rows
            .iter()
            .rposition(|row| row.trim() == "4. Block")
            .unwrap();
        let idle_rows: Vec<&str> = idle.lines().collect();
        let quoted = format!(
            "{}\n{}\n",
            rows[start..=end].join("\n"),
            idle_rows[idle_rows.len() - 4..].join("\n")
        );
        assert!(quoted.lines().count() <= 24, "{quoted}");
        assert!(
            crate::client::muse_verified_process_editor_rows(&quoted).is_some(),
            "the idle editor is drawn:\n{quoted}"
        );
        assert!(peer_approval_prompt_line(&quoted).is_none(), "{quoted}");
        assert!(!crate::harness_tui::muse::MuseTui::peer_approval_form(
            &quoted
        ));
        assert!(blocked_finding(&quoted, Some("muse")).is_none(), "{quoted}");
    }

    #[test]
    fn the_muse_peer_dialog_reads_over_the_terminals_panel() {
        // #2436: Muse draws its terminals panel between the bottom rule
        // and the status line while a shell or sub-agent exists, so the
        // peer tail must not read that live layout as later transcript
        // text. No capture holds the dialog and the panel together: the
        // rows below are the recorded ones, spliced between the recorded
        // dialog's closing rule and its status line, where the panel
        // captures draw them under the editor's bottom rule.
        let peer = include_str!("../testdata/muse-busy/muse-peer-approval.txt");
        let focused = include_str!("../testdata/muse-busy/muse-peer-approval-focused.txt");
        let panel = |capture: &str| {
            let rows: Vec<&str> = capture.lines().collect();
            let header = rows
                .iter()
                .position(|row| row.starts_with("main · "))
                .unwrap();
            rows[header..rows.len() - 1].join("\n")
        };
        let shell_panel = panel(include_str!("../testdata/muse-busy/muse-steered.txt"));
        let subagent_panel = panel(include_str!(
            "../testdata/muse-busy/muse-subagent-panel.txt"
        ));
        let (header, shell) = shell_panel.split_once('\n').unwrap();
        let (_, subagent) = subagent_panel.split_once('\n').unwrap();
        // Both recorded items at once, the shell's tree glyph moved to
        // the one Muse draws for a row another row follows.
        let shell_first = shell.replacen('└', "├", 1);
        let both = format!("{header}\n{shell_first}\n{subagent}");
        let with_rows = |screen: &str, inserted: &str| {
            let rows: Vec<&str> = screen.lines().collect();
            assert!(
                rows[rows.len() - 2].chars().all(|c| c == '─'),
                "the closing rule stands above the status line:\n{screen}"
            );
            format!(
                "{}\n{inserted}\n{}\n",
                rows[..rows.len() - 1].join("\n"),
                rows[rows.len() - 1]
            )
        };
        for screen in [peer, focused] {
            for inserted in [&shell_panel, &subagent_panel, &both] {
                let screen = with_rows(screen, inserted);
                assert_eq!(
                    peer_approval_prompt_line(&screen).as_deref(),
                    Some(
                        "Message from coordinator (choices: Allow once / Reject once / \
                         Allow for this session / Block)"
                    ),
                    "{screen}"
                );
                assert!(crate::harness_tui::muse::MuseTui::peer_approval_form(
                    &screen
                ));
                assert!(
                    crate::harness_tui::permission_denial(Some("muse"), &screen).is_none(),
                    "{screen}"
                );
            }
        }
        // Panel rows do not consume the dialog's row budget. An
        // 11-line message puts the focused heading exactly 24 rows
        // from the screen bottom, so a bottom-anchored window found
        // it only until a panel was drawn under it; the same dialog
        // must read over a full panel, and over more tree rows than
        // the budget itself, because the tail sets no cap on them
        // and a merely larger window would only move the boundary.
        // The budget still bounds the dialog: a 15-line message
        // makes the heading the 24th row ending at the menu, and
        // one more line pushes it out, panel or not.
        let long_message = |lines: usize| {
            let quoted = (1..=lines)
                .map(|line| format!("  \"message line {line}\""))
                .collect::<Vec<_>>()
                .join("\n");
            let screen = focused.replace(
                "  \"The gate queue moved; may I re-run your shard on the new base?\"",
                &quoted,
            );
            assert_ne!(screen, focused);
            screen
        };
        let panel_rows = |items: usize| {
            format!(
                "{header}\n{}\n└ +2",
                (1..=items)
                    .map(|item| format!("├ ◆ item {item}  running"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let spans = |screen: &str| {
            let rows: Vec<&str> = screen.lines().collect();
            let heading = rows
                .iter()
                .position(|row| row.starts_with("Message from "))
                .unwrap();
            let menu = rows
                .iter()
                .rposition(|row| row.trim() == "4. Block")
                .unwrap();
            (menu + 1 - heading, rows.len() - heading)
        };
        let fits_without_panel = long_message(11);
        assert_eq!(spans(&fits_without_panel), (20, 24));
        assert_eq!(
            spans(&with_rows(&fits_without_panel, &panel_rows(4))),
            (20, 30)
        );
        let at_budget = long_message(15);
        assert_eq!(spans(&at_budget), (24, 28));
        for screen in [
            fits_without_panel.clone(),
            with_rows(&fits_without_panel, &panel_rows(4)),
            with_rows(&fits_without_panel, &panel_rows(30)),
            at_budget.clone(),
            with_rows(&at_budget, &panel_rows(4)),
        ] {
            assert_eq!(
                peer_approval_prompt_line(&screen).as_deref(),
                Some(
                    "Message from coordinator (choices: Allow once / Reject once / \
                     Allow for this session / Block)"
                ),
                "{screen}"
            );
        }
        let over_budget = long_message(16);
        assert_eq!(spans(&over_budget), (25, 29));
        for screen in [over_budget.clone(), with_rows(&over_budget, &panel_rows(4))] {
            assert!(peer_approval_prompt_line(&screen).is_none(), "{screen}");
        }
        // Only the known panel, only in its place: tree rows no header
        // opens, another header, a non-tree row, the panel below the
        // status line, and later text under it are not the live bottom.
        for (name, screen) in [
            (
                "tree rows with no header",
                with_rows(peer, &format!("{shell_first}\n{subagent}")),
            ),
            (
                "another header",
                with_rows(peer, &shell_panel.replacen("main ·", "terminals ·", 1)),
            ),
            (
                "a non-tree row under the header",
                with_rows(peer, &format!("{header}\n◆ later work")),
            ),
            (
                "the panel below the status line",
                format!("{}\n{shell_panel}\n", peer.trim_end()),
            ),
            (
                "text after the panel and status",
                format!("{}◆ later work\n", with_rows(peer, &shell_panel)),
            ),
        ] {
            assert!(
                peer_approval_prompt_line(&screen).is_none(),
                "{name}:\n{screen}"
            );
        }
        // The command form keeps the strict #2421 tail: recognising it
        // sends Escape, and no capture shows that form over a panel, so
        // the spliced rows that only guard a peer dialog prove no key.
        let approval = include_str!("../testdata/muse-busy/muse-approval.txt");
        assert!(crate::harness_tui::permission_denial(Some("muse"), approval).is_some());
        for inserted in [&shell_panel, &subagent_panel, &both] {
            let screen = with_rows(approval, inserted);
            assert!(
                crate::harness_tui::permission_denial(Some("muse"), &screen).is_none(),
                "{screen}"
            );
        }
    }

    #[test]
    fn only_a_muse_or_unknown_pane_can_be_at_the_peer_dialog() {
        // #2436: the gate is the peer leg only. A named harness with no
        // TUI adapter (agy) is still known not to be Muse; nobody
        // naming the pane leaves the strict shape guarding it.
        let peer = include_str!("../testdata/muse-busy/muse-peer-approval.txt");
        let focused = include_str!("../testdata/muse-busy/muse-peer-approval-focused.txt");
        for screen in [peer, focused] {
            for harness in [Some("muse"), Some("unknown"), Some(""), None] {
                let detail = approval_prompt_line(screen, harness)
                    .unwrap_or_else(|| panic!("{harness:?}:\n{screen}"));
                assert!(detail.contains("Message from coordinator"), "{detail}");
                assert!(detail.contains("Allow once"), "{detail}");
                assert!(detail.contains("Block"), "{detail}");
                assert_eq!(
                    blocked_finding(screen, harness).map(|(kind, _)| kind),
                    Some(EpisodeKind::ApprovalPrompt),
                    "{harness:?}"
                );
            }
            for harness in ["claude", "codex", "agy", "agentcloud", "a-future-harness"] {
                assert!(
                    approval_prompt_line(screen, Some(harness)).is_none(),
                    "{harness}"
                );
                assert!(
                    blocked_finding(screen, Some(harness)).is_none(),
                    "{harness}"
                );
            }
        }
        // The recorded Claude quote is no harness's prompt, and a generic
        // approval phrase still reads for a harness the peer gate skips.
        let quote = include_str!("../tests/fixtures/tui/claude-quoting-muse-peer.txt");
        for harness in [
            Some("muse"),
            Some("claude"),
            Some("codex"),
            Some("agy"),
            Some("agentcloud"),
            Some("unknown"),
            Some(""),
            None,
        ] {
            assert!(
                approval_prompt_line(quote, harness).is_none(),
                "{harness:?}"
            );
        }
        assert_eq!(
            approval_prompt_line("● Bash(make)\nDo you want to proceed?\n", Some("claude"))
                .as_deref(),
            Some("Do you want to proceed?")
        );
    }

    // ---- #570 agent-progress-monitoring: what "working" means -------------------------------

    use crate::harness::transcript::{Activity, ToolCall, ToolLimit};
    use crate::work_state::fake::FakeProc;
    use crate::work_state::{sample, WorkSample};

    const CODEX_LONG: &str = include_str!("../testdata/harness-turns/codex-long-turn-queued.txt");
    const CODEX_AFTER: &str = include_str!("../testdata/harness-turns/codex-after-interrupt.txt");

    /// The one batched notice sent so far, as text.
    fn only_notice(notifier: &RecordingNotifier) -> &str {
        assert_eq!(notifier.sent.len(), 1, "{:?}", notifier.sent);
        &notifier.sent[0].1
    }

    fn working(name: &str, screen: &str, work: Option<WorkSample>) -> Observation {
        Observation {
            work,
            ..observation(name, "working", Some(screen))
        }
    }

    #[test]
    fn a_46_hour_turn_with_queued_input_is_reported_with_its_age_and_queue() {
        let options = options();
        let mut probe = ScriptedProbe(vec![
            vec![working("lane-a", CODEX_AFTER, None)],
            vec![working("lane-a", CODEX_LONG, None)],
            vec![working("lane-a", CODEX_LONG, None)],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        // A ten-minute turn with nothing queued is healthy.
        let young = pass(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_ne!(young["episodes"][0]["kind"], "turn-queued", "{young}");
        let report = pass(&mut probe, &mut notifier, &mut state, 1_060.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "turn-queued", "{report}");
        assert!(only_notice(&notifier).contains(
            "- lane-a: inside one turn for 46 h 54 m; 4 inputs queued in Codex's queued follow-up inputs, submitted only when the turn ends"
        ));
        // The timer moves on; it is the same episode, reported once.
        pass(&mut probe, &mut notifier, &mut state, 1_120.0, &options);
        assert_eq!(notifier.sent.len(), 1);
        assert!(notifier.interrupted.is_empty(), "report only by default");
    }

    fn auto_options() -> WatchAgentsOptions {
        WatchAgentsOptions {
            auto_deliver: AutoDeliver {
                after: Duration::from_secs(3600),
                checks: 2,
                urgent_after: Duration::from_secs(900),
                opt_out: vec!["lane-b".to_owned()],
            },
            ..options()
        }
    }

    /// A harness with no tool under it, as one /proc sample.
    fn idle_harness() -> Option<WorkSample> {
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "codex");
        sample(&proc, 100, None)
    }

    /// A harness whose one tool has used `ticks` of CPU.
    fn busy_harness(ticks: u64) -> Option<WorkSample> {
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "codex")
            .spawn(200, 100, 'S', "/bin/bash -c make validate")
            .burn(200, ticks);
        sample(&proc, 100, None)
    }

    #[test]
    fn a_stuck_turn_with_queued_input_is_interrupted_once_after_the_window_and_the_notice_says_why()
    {
        let options = auto_options();
        let round = || {
            vec![
                working("lane-a", CODEX_LONG, idle_harness()),
                working("lane-b", CODEX_LONG, idle_harness()),
            ]
        };
        let mut probe = ScriptedProbe(vec![round(), round(), round(), round()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let early = pass(&mut probe, &mut notifier, &mut state, 1_800.0, &options);
        assert!(
            notifier.interrupted.is_empty(),
            "one still pass is not enough: {early}"
        );
        let report = pass(&mut probe, &mut notifier, &mut state, 3_700.0, &options);
        assert_eq!(
            notifier.interrupted,
            ["lane-a"],
            "lane-b opted out: {report}"
        );
        assert_eq!(report["auto_interrupts"][0]["acted"], true, "{report}");
        let text = notifier
            .sent
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("- lane-a: auto-interrupted: no progress for 1 h 1 m over 2 checks (screen unchanged, no tool running; no transcript found); 4 input(s) queued; interrupted the turn after 46 h 54 m"),
            "{text}"
        );
        assert!(!text.contains("- lane-b: auto-interrupted"), "{text}");
        pass(&mut probe, &mut notifier, &mut state, 3_760.0, &options);
        assert_eq!(notifier.interrupted, ["lane-a"], "once per stuck stretch");
    }

    #[test]
    fn a_progressing_tool_or_new_transcript_output_holds_off_the_interrupt() {
        let options = auto_options();
        let progressing = |ticks: u64, output: f64| {
            vec![
                working("cpu", CODEX_LONG, busy_harness(ticks)),
                Observation {
                    transcript: Some(Activity {
                        last_progress_at: Some(output),
                        last_output_at: Some(output),
                        ..Activity::default()
                    }),
                    ..working("talking", CODEX_LONG, idle_harness())
                },
            ]
        };
        let mut probe = ScriptedProbe(vec![
            progressing(10, 0.0),
            progressing(20, 1_700.0),
            progressing(30, 3_600.0),
            progressing(40, 5_000.0),
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for now in [0.0, 1_800.0, 3_700.0, 5_600.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        assert!(
            notifier.interrupted.is_empty(),
            "{:?}",
            notifier.interrupted
        );
        assert_eq!(state.agents["cpu"].still_passes, 0);
    }

    #[test]
    fn urgent_input_is_delivered_after_the_shorter_window() {
        let options = auto_options();
        let urgent = || {
            vec![Observation {
                backlog: crate::turn_state::Backlog {
                    waiting: 1,
                    deliverable: 1,
                    urgent: 1,
                    ..crate::turn_state::Backlog::default()
                },
                ..working("lane-a", CODEX_AFTER, idle_harness())
            }]
        };
        let mut probe = ScriptedProbe(vec![urgent(), urgent(), urgent()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for now in [0.0, 500.0, 1_000.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        assert_eq!(notifier.interrupted, ["lane-a"]);
        assert!(
            notifier
                .sent
                .iter()
                .any(|(_, text, _)| text.contains("1 input(s) queued, marked urgent")),
            "{:?}",
            notifier.sent
        );
    }

    #[test]
    fn nothing_queued_a_prompt_a_draft_or_no_proc_sample_means_no_interrupt() {
        let mut options = auto_options();
        options.auto_deliver.opt_out.clear();
        let prompt = format!("{CODEX_LONG}\nWould you like to run the following command?\n");
        let draft = CODEX_LONG.replace(
            "» Ask Codex to do anything",
            "» an operator's half-typed note",
        );
        let round = || {
            vec![
                working("nothing-queued", CODEX_AFTER, idle_harness()),
                working("prompt", &prompt, idle_harness()),
                working("draft", &draft, idle_harness()),
                working("unsampled", CODEX_LONG, None),
            ]
        };
        let mut probe = ScriptedProbe(vec![round(), round(), round()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for now in [0.0, 1_800.0, 3_700.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        assert!(
            notifier.interrupted.is_empty(),
            "{:?}",
            notifier.interrupted
        );
        // Off entirely.
        let mut options = auto_options();
        options.auto_deliver.after = Duration::ZERO;
        let mut probe = ScriptedProbe(vec![
            vec![working("lane-a", CODEX_LONG, idle_harness())],
            vec![working("lane-a", CODEX_LONG, idle_harness())],
            vec![working("lane-a", CODEX_LONG, idle_harness())],
        ]);
        let mut state = WatchState::default();
        for now in [0.0, 1_800.0, 3_700.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        assert!(notifier.interrupted.is_empty());
    }

    #[test]
    fn an_interrupt_that_pressed_nothing_sends_no_notice_and_the_next_pass_judges_again() {
        let options = auto_options();
        let round = || vec![working("lane-a", CODEX_LONG, idle_harness())];
        let mut probe = ScriptedProbe(vec![round(), round(), round(), round()]);
        let mut notifier = RecordingNotifier {
            press_nothing: true,
            ..RecordingNotifier::default()
        };
        let mut state = WatchState::default();
        for now in [0.0, 1_800.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        let report = pass(&mut probe, &mut notifier, &mut state, 3_700.0, &options);
        assert_eq!(notifier.interrupted, ["lane-a"]);
        assert_eq!(report["auto_interrupts"][0]["acted"], false, "{report}");
        assert!(
            !notifier
                .sent
                .iter()
                .any(|(_, text, _)| text.contains("auto-interrupted")),
            "{:?}",
            notifier.sent
        );
        assert!(state.agents["lane-a"].auto_interrupted_at.is_none());
        pass(&mut probe, &mut notifier, &mut state, 3_760.0, &options);
        assert_eq!(notifier.interrupted, ["lane-a", "lane-a"], "tried again");
    }

    #[test]
    fn a_turn_waiting_on_a_person_or_a_moving_sub_agent_is_not_interrupted() {
        let options = auto_options();
        let asking = Activity {
            tool: Some(call(
                "AskUserQuestion",
                "Which branch?",
                0.0,
                ToolLimit::None,
            )),
            open_tools: 1,
            ..Activity::default()
        };
        let dialog = format!("{CODEX_LONG}\n Do you want to make this edit to main.rs?\n");
        let sub_agent = |at: f64| Activity {
            related_progress_at: Some(at),
            ..Activity::default()
        };
        let round = |at: f64| {
            vec![
                Observation {
                    transcript: Some(asking.clone()),
                    ..working("asking", CODEX_LONG, idle_harness())
                },
                working("dialog", &dialog, idle_harness()),
                Observation {
                    transcript: Some(sub_agent(at)),
                    ..working("delegating", CODEX_LONG, idle_harness())
                },
            ]
        };
        let mut probe = ScriptedProbe(vec![round(0.0), round(1_000.0), round(3_000.0)]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for now in [0.0, 1_800.0, 3_700.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        assert!(
            notifier.interrupted.is_empty(),
            "{:?}",
            notifier.interrupted
        );
    }

    #[test]
    fn a_check_only_pass_reports_a_due_interrupt_without_pressing_anything() {
        let mut options = auto_options();
        options.check_only = true;
        let round = || vec![working("lane-a", CODEX_LONG, idle_harness())];
        let mut probe = ScriptedProbe(vec![round(), round(), round()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 1_800.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 3_700.0, &options);
        assert!(notifier.interrupted.is_empty());
        assert_eq!(report["auto_interrupts"][0]["due"], true, "{report}");
        assert_eq!(report["auto_interrupts"][0]["acted"], false, "{report}");
    }

    const THINKING: &str =
        "● Looking into it.\n\n✻ Pondering… (5m 0s · ↓ 2.1k tokens · esc to interrupt)\n";

    fn with_transcript(name: &str, activity: Activity) -> Observation {
        Observation {
            harness: Some("claude".to_owned()),
            transcript: Some(activity),
            ..working(name, THINKING, idle_harness())
        }
    }

    fn call(name: &str, command: &str, started_at: f64, limit: ToolLimit) -> ToolCall {
        ToolCall {
            id: "call".to_owned(),
            name: name.to_owned(),
            command: Some(command.to_owned()),
            started_at,
            limit,
        }
    }

    #[test]
    fn a_tool_call_with_no_timeout_is_reported_once_it_runs_past_its_window() {
        let options = options();
        let activity = Activity {
            last_progress_at: Some(100.0),
            tool: Some(call("Agent", "Review the change", 100.0, ToolLimit::None)),
            open_tools: 1,
            ..Activity::default()
        };
        let mut probe = ScriptedProbe(vec![
            vec![with_transcript("lane-a", activity.clone())],
            vec![with_transcript("lane-a", activity)],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 3_000.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 4_000.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "untimed-tool", "{report}");
        assert_eq!(
            only_notice(&notifier).lines().nth(1).unwrap(),
            "- lane-a: tool call running 1 h 5 m with no timeout: Agent `Review the change`; no process under the harness"
        );
        assert_eq!(
            report["activity"][0]["transcript"]["tool"]["name"], "Agent",
            "{report}"
        );
        assert_eq!(
            report["activity"][0]["transcript"]["tool"]["limit"]["kind"], "none",
            "{report}"
        );
    }

    #[test]
    fn a_call_no_process_runs_for_is_tool_blocked_and_an_open_request_is_named_when_silent() {
        let options = options();
        let blocked = Activity {
            last_progress_at: Some(100.0),
            tool: Some(call(
                "WebFetch",
                "https://example.invalid/report",
                100.0,
                ToolLimit::Explicit(600.0),
            )),
            open_tools: 1,
            ..Activity::default()
        };
        let waiting = Activity {
            last_progress_at: Some(150.0),
            request_since: Some(150.0),
            ..Activity::default()
        };
        let mut probe = ScriptedProbe(vec![
            vec![
                with_transcript("fetch", blocked.clone()),
                with_transcript("asking", waiting.clone()),
            ],
            vec![
                with_transcript("fetch", blocked),
                with_transcript("asking", waiting),
            ],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 200.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 2_100.0, &options);
        let text = only_notice(&notifier);
        assert!(
            text.contains("- fetch: tool blocked 31 min: the transcript shows WebFetch `https://example.invalid/report` called 33 min ago, timeout 600 s, with no process under the harness and no output since"),
            "{text}\n{report}"
        );
        assert!(
            text.contains("- asking: model stream silent 31 min: a model request has been open 32 min with nothing back and no tool is running"),
            "{text}\n{report}"
        );
    }

    #[test]
    fn hourly_activity_is_not_progress_when_the_declared_metric_stands_still() {
        let options = options();
        let reading = |value: &str| crate::progress_metric::Reading {
            value: Some(value.to_owned()),
            error: None,
            window_seconds: 6.0 * 3600.0,
            source: "/work/status.md".to_owned(),
        };
        let lane = |hour: u32, value: &str| Observation {
            progress: Some(reading(value)),
            // A new status line every hour: the screen keeps changing.
            ..observation(
                "lane-a",
                "working",
                Some(&format!("• Ran echo heartbeat {hour}\n")),
            )
        };
        let mut probe = ScriptedProbe(
            (0..8)
                .map(|hour| vec![lane(hour, "crashes recorded: 0")])
                .chain([vec![lane(8, "crashes recorded: 1")]])
                .collect(),
        );
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for hour in 0..6 {
            pass(
                &mut probe,
                &mut notifier,
                &mut state,
                f64::from(hour) * 3600.0,
                &options,
            );
        }
        assert!(notifier.sent.is_empty(), "five hours is inside the window");
        let report = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            6.0 * 3600.0,
            &options,
        );
        assert_eq!(report["episodes"][0]["kind"], "no-progress", "{report}");
        assert!(only_notice(&notifier).contains(
            "- lane-a: no progress for 6 h 0 m: /work/status.md unchanged while it works (\"crashes recorded: 0\")"
        ));
        pass(
            &mut probe,
            &mut notifier,
            &mut state,
            7.0 * 3600.0,
            &options,
        );
        let moved = pass(
            &mut probe,
            &mut notifier,
            &mut state,
            8.0 * 3600.0,
            &options,
        );
        assert_ne!(
            moved["episodes"][0]["kind"], "no-progress",
            "the metric moved: {moved}"
        );
    }

    /// A harness (PID 100) running `cargo build` (PID 201, under shell 200) that sleeps on a
    /// file lock held by a `cargo` process (PID 900) carrying a sentinel
    /// argument no notice may repeat (#2290).
    fn lock_waiter() -> FakeProc {
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude")
            .spawn(200, 100, 'S', "/bin/bash -c cargo build --release")
            .spawn(201, 200, 'S', "cargo build --release")
            .sleep_in(200, "do_wait")
            .sleep_in(201, "locks_lock_inode_wait")
            .open(201, 3, "/work/target/release/.cargo-lock", Some("00:2e:77"))
            .spawn(900, 1, 'S', "cargo test SENTINEL-private-argument");
        proc.locks = "7: FLOCK  ADVISORY  WRITE 900 00:2e:77 0 EOF\n7: -> FLOCK  ADVISORY  WRITE 201 00:2e:77 0 EOF\n".to_owned();
        proc
    }

    const STILL_SCREEN: &str = "● Bash(cargo build --release)\n  ⎿  Running…\n\n✻ Baking… (3m 2s · ↓ 1.2k tokens · esc to interrupt)\n";

    #[test]
    fn a_tool_blocked_on_a_lock_names_the_holder_and_a_progressing_tool_is_healthy() {
        let options = options();
        let blocked = sample(&lock_waiter(), 100, None);
        let mut burning = lock_waiter();
        burning.processes.iter_mut().for_each(|row| {
            if row.pid == 201 {
                row.state = 'R';
            }
        });
        let mut later = burning.clone();
        later.burn(201, 900);
        let mut probe = ScriptedProbe(vec![
            vec![working("lane-a", STILL_SCREEN, blocked.clone())],
            vec![working(
                "lane-a",
                &STILL_SCREEN.replace("3m 2s", "34m 40s"),
                blocked,
            )],
            vec![working("busy", STILL_SCREEN, sample(&burning, 100, None))],
            vec![working("busy", STILL_SCREEN, sample(&later, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        // Only the turn timer moved in 31 minutes: that is not output.
        let report = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "tool-blocked", "{report}");
        assert_eq!(
            only_notice(&notifier).lines().nth(1).unwrap(),
            "- lane-a: tool blocked 31 min: `cargo build --release` (PID 201) waits on a file lock on /work/target/release/.cargo-lock held by PID 900 (cargo)"
        );
        assert!(
            !only_notice(&notifier).contains("SENTINEL"),
            "the holder's argv never reaches the notice (#2290)"
        );
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let healthy = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert!(
            !healthy["episodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["agent"] == "busy"),
            "a tool using CPU is progress even when the screen is still: {healthy}"
        );
    }

    #[test]
    fn a_gate_step_blocked_on_a_lock_is_named_while_its_siblings_run() {
        let options = options();
        let gate = |sibling_ticks: u64| {
            let mut proc = FakeProc::default();
            proc.spawn(100, 1, 'S', "codex")
                .spawn(200, 100, 'S', "bash -lc python3 scripts/validate.py")
                .spawn(201, 200, 'S', "dagrun run --dag validation.dag.yaml")
                .open(201, 9, "/tmp/gate/journal.jsonl", None)
                .spawn(300, 201, 'S', "cargo test -p agentctl")
                .sleep_in(300, "locks_lock_inode_wait")
                .open(
                    300,
                    4,
                    "/work/rs/target/debug/.cargo-lock",
                    Some("00:2e:91"),
                )
                .spawn(301, 201, 'R', "pytest py/tests")
                .burn(301, sibling_ticks)
                .spawn(900, 1, 'S', "cargo build --release");
            proc.locks = "3: FLOCK  ADVISORY  WRITE 900 00:2e:91 0 EOF\n3: -> FLOCK  ADVISORY  WRITE 300 00:2e:91 0 EOF\n".to_owned();
            proc.files.insert(
                "/tmp/gate/journal.jsonl".to_owned(),
                [
                    r#"{"ts":"100.0","event":"step_start","step":"rust-agentctl","pid":"300","cmd":"cargo test -p agentctl"}"#,
                    r#"{"ts":"100.0","event":"step_start","step":"py-unit","pid":"301","cmd":"pytest py/tests"}"#,
                ]
                .join("\n"),
            );
            sample(&proc, 100, None)
        };
        let mut probe = ScriptedProbe(vec![
            vec![working(
                "lane-a",
                "• Working (1m 0s • esc to interrupt)\n",
                gate(10),
            )],
            vec![working(
                "lane-a",
                "• Working (41m 0s • esc to interrupt)\n",
                gate(9000),
            )],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 100.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 2_500.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "tool-blocked", "{report}");
        assert_eq!(
            only_notice(&notifier).lines().nth(1).unwrap(),
            "- lane-a: gate step rust-agentctl blocked 40 min: `cargo test -p agentctl` (PID 300) waits on a file lock on /work/rs/target/debug/.cargo-lock held by PID 900 (cargo)"
        );
    }

    #[test]
    fn a_gate_step_past_its_recorded_p95_is_reported() {
        let mut options = options();
        let mut csv = "step,elapsed_s\n".to_owned();
        for seconds in [1500, 1600, 1700, 1800, 1860] {
            csv.push_str(&format!("rust-agentctl,{seconds}\n"));
        }
        options.step_history.add_csv(&csv);
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "codex")
            .spawn(200, 100, 'S', "bash -lc dagrun run")
            .spawn(201, 200, 'S', "dagrun run --dag validation.dag.yaml")
            .open(201, 9, "/tmp/gate/journal.jsonl", None)
            .spawn(300, 201, 'R', "cargo test -p agentctl");
        proc.files.insert(
            "/tmp/gate/journal.jsonl".to_owned(),
            r#"{"ts":"1000.0","event":"step_start","step":"rust-agentctl","pid":"300","cmd":"cargo test"}"#.to_owned(),
        );
        let mut probe = ScriptedProbe(vec![vec![working(
            "lane-a",
            "• Working (50m 0s • esc to interrupt)\n",
            sample(&proc, 100, None),
        )]]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let report = pass(&mut probe, &mut notifier, &mut state, 4_000.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "over-expected", "{report}");
        assert!(only_notice(&notifier).contains(
            "- lane-a: gate step rust-agentctl running 50 min, past its p95 of 31 min over 5 recorded runs"
        ));
    }

    #[test]
    fn a_silent_stream_with_no_tool_is_reported_and_moving_tokens_are_not() {
        let options = options();
        let mut proc = FakeProc::default();
        proc.spawn(100, 1, 'S', "claude")
            .spawn(150, 100, 'S', "node /opt/mcp/server.js");
        let idle_harness = sample(&proc, 100, None);
        assert_eq!(
            idle_harness.as_ref().unwrap().items,
            vec![],
            "an MCP server is not a tool"
        );
        let thinking = |timer: &str, tokens: &str| {
            format!("● Looking into it.\n\n✻ Pondering… ({timer} · ↓ {tokens} tokens · esc to interrupt)\n")
        };
        let mut probe = ScriptedProbe(vec![
            vec![working(
                "silent",
                &thinking("1m 0s", "2.1k"),
                idle_harness.clone(),
            )],
            vec![working(
                "silent",
                &thinking("32m 0s", "2.1k"),
                idle_harness.clone(),
            )],
            vec![working(
                "streaming",
                &thinking("1m 0s", "2.1k"),
                idle_harness.clone(),
            )],
            vec![working(
                "streaming",
                &thinking("32m 0s", "9.8k"),
                idle_harness,
            )],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "stream-silent", "{report}");
        assert_eq!(
            only_notice(&notifier).lines().nth(1).unwrap(),
            "- silent: model stream silent 31 min: the transcript and the token counter have not moved and no tool is running"
        );
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let streaming = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert!(!streaming["episodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["agent"] == "streaming"));
    }

    #[test]
    fn loops_and_retry_banners_are_reported_once_they_hold() {
        let options = options();
        let repeated = "• Ran cargo test -p kiln\n  └ error: 1 failed\n• Ran cargo test -p kiln\n  └ error: 1 failed\n• Ran cargo test -p kiln\n  └ error: 1 failed\n\n• Working (5m 0s • esc to interrupt)\n";
        let retrying = "● Thinking about it\n  ⎿  API Error (overloaded) · Retrying in 8 seconds… (attempt 4/10)\n\n✻ Pondering… (2m 0s · esc to interrupt)\n";
        let errors = "● Bash(make a)\n  ⎿  Error: connection refused\n● Edit(config.toml)\n● Bash(make b)\n  ⎿  Error: connection refused\n● Bash(make c)\n  ⎿  Error: connection refused\n";
        assert_eq!(
            repeated_activity(repeated, 3).unwrap(),
            "the same command ran 3 times in a row: cargo test -p kiln"
        );
        assert!(repeated_activity(retrying, 3)
            .unwrap()
            .starts_with("retry banner: ⎿  API Error (overloaded) · Retrying in 8 seconds"));
        assert_eq!(
            repeated_activity(errors, 3).unwrap(),
            "the same error in 3 attempts: Error: connection refused"
        );
        // One compiler run that prints one error for three places is one attempt.
        let one_run = "● Bash(cargo build)\n  ⎿  error[E0308]: mismatched types\n     error[E0308]: mismatched types\n     error[E0308]: mismatched types\n";
        assert_eq!(repeated_activity(one_run, 3), None);
        assert_eq!(repeated_activity("• Ran a\n• Ran b\n• Ran a\n", 3), None);
        let fix_and_test = "• Ran cargo test\n• Edited src/lib.rs (+2 -1)\n• Ran cargo test\n• Edited src/lib.rs (+1 -1)\n• Ran cargo test\n";
        assert_eq!(
            repeated_activity(fix_and_test, 3),
            None,
            "edits between runs are progress"
        );
        assert_eq!(
            repeated_activity("  └ reconnecting to the database (attempt 2/5)\n", 3),
            None,
            "tool output is not a harness banner"
        );
        assert!(repeated_activity("⚠ Reconnecting... 2/5\n", 3).is_some());
        let mut probe = ScriptedProbe(vec![
            vec![working("lane-a", repeated, None)],
            vec![working("lane-a", repeated, None)],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        assert!(
            notifier.sent.is_empty(),
            "a loop is given --loop-minutes to clear"
        );
        pass(&mut probe, &mut notifier, &mut state, 600.0, &options);
        assert!(only_notice(&notifier)
            .contains("- lane-a: the same command ran 3 times in a row: cargo test -p kiln"));
    }

    #[test]
    fn waiting_on_a_dead_or_idle_background_shell_is_reported_and_a_running_one_is_not() {
        let options = options();
        let footer = "● Started the gate in the background.\n\n❯\u{a0}\n\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage\n";
        let idle = |work: Option<WorkSample>| Observation {
            work,
            ..observation("lane-a", "idle", Some(footer))
        };
        let mut gone = FakeProc::default();
        gone.spawn(100, 1, 'S', "claude");
        let mut stuck = FakeProc::default();
        stuck
            .spawn(100, 1, 'S', "claude")
            .spawn(200, 100, 'S', "/bin/bash -c python3 scripts/validate.py")
            .sleep_in(200, "pipe_read");
        let mut running = stuck.clone();
        running.processes[1].state = 'R';
        let mut running_later = running.clone();
        running_later.burn(200, 50);
        let mut probe = ScriptedProbe(vec![
            vec![idle(sample(&gone, 100, None))],
            vec![idle(sample(&gone, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let report = pass(&mut probe, &mut notifier, &mut state, 900.0, &options);
        assert_eq!(report["episodes"][0]["kind"], "background-wait", "{report}");
        assert_eq!(report["episodes"][0]["due"], true, "{report}");
        assert!(only_notice(&notifier).contains(
            "- lane-a: status idle waiting on background work the screen counts (1 shell), but no shell runs under its harness"
        ));

        let mut probe = ScriptedProbe(vec![
            vec![idle(sample(&stuck, 100, None))],
            vec![idle(sample(&stuck, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert!(only_notice(&notifier).contains(
            "- lane-a: status idle waiting on background work (1 shell) that is idle: tool blocked 31 min: `/bin/bash -c python3 scripts/validate.py` (PID 200) waits on a pipe"
        ));

        let mut probe = ScriptedProbe(vec![
            vec![idle(sample(&running, 100, None))],
            vec![idle(sample(&running_later, 100, None))],
        ]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        pass(&mut probe, &mut notifier, &mut state, 0.0, &options);
        let healthy = pass(&mut probe, &mut notifier, &mut state, 1_860.0, &options);
        assert_eq!(healthy["episodes"], json!([]), "{healthy}");
    }

    /// A headless agent's observation: no screen, its log reduced to `view`.
    fn headless(status: &str, view: crate::headless::watch::View) -> Observation {
        Observation {
            harness: Some("claude".to_owned()),
            headless: Some(view),
            ..observation("lead", status, None)
        }
    }

    fn view_at(last_seq: u64, last_event_at: f64) -> crate::headless::watch::View {
        crate::headless::watch::View {
            last_seq,
            last_event_at: Some(last_event_at),
            turn: 7,
            ..crate::headless::watch::View::default()
        }
    }

    fn due_kinds(state: &WatchState) -> Vec<&'static str> {
        state
            .pending
            .iter()
            .map(|notice| notice.kind.as_str())
            .collect()
    }

    #[test]
    fn a_headless_turn_whose_log_stops_moving_is_stalled_from_its_last_event() {
        let options = options();
        let mut state = WatchState::default();
        let busy = |seq, at| crate::headless::watch::View {
            busy_since: Some(0.0),
            open_tool: Some(("Bash".to_owned(), "make validate".to_owned(), 100.0)),
            ..view_at(seq, at)
        };
        // Events keep arriving: never due, however long the turn.
        for minute in 0..40 {
            let now = f64::from(minute) * 60.0;
            update_episode(
                &mut state,
                &headless("working", busy(minute as u64 + 1, now)),
                now,
                &options,
            );
        }
        assert!(state.pending.is_empty(), "{:?}", due_kinds(&state));
        // Then silence: due once the log has not moved for the stall threshold (30 min here).
        let quiet_from = 39.0 * 60.0;
        let row = update_episode(
            &mut state,
            &headless("working", busy(40, quiet_from)),
            quiet_from + 1_700.0,
            &options,
        )
        .unwrap();
        assert_eq!(row["kind"], "stalled");
        assert_eq!(row["due"], false);
        let row = update_episode(
            &mut state,
            &headless("working", busy(40, quiet_from)),
            quiet_from + 1_810.0,
            &options,
        )
        .unwrap();
        assert_eq!(row["due"], true, "{row}");
        assert_eq!(due_kinds(&state), vec!["stalled"]);
        let detail = row["detail"].as_str().unwrap();
        assert!(
            detail.contains("event log silent for 30 min") && detail.contains("Bash running for"),
            "{detail}"
        );
        // A new event ends the episode.
        let row = update_episode(
            &mut state,
            &headless("working", busy(41, quiet_from + 1_900.0)),
            quiet_from + 1_900.0,
            &options,
        );
        assert!(row.is_none_or(|row| row["due"] == false));
    }

    #[test]
    fn a_headless_prompt_waiting_for_the_owner_is_an_approval_episode() {
        // #671 headless-approval-surface: the wrapper holds the prompt; the coordinator hears
        // of it after the approval threshold (5 min here), not the stall threshold.
        let options = options();
        let mut state = WatchState::default();
        let waiting = crate::headless::watch::View {
            busy_since: Some(0.0),
            pending_approval: Some((
                "a42".to_owned(),
                "Bash".to_owned(),
                "git push origin main".to_owned(),
                60.0,
            )),
            ..view_at(42, 60.0)
        };
        let row = update_episode(
            &mut state,
            &headless("working", waiting.clone()),
            300.0,
            &options,
        )
        .unwrap();
        assert_eq!(row["kind"], "approval-prompt");
        assert_eq!(row["due"], false);
        let row =
            update_episode(&mut state, &headless("working", waiting), 361.0, &options).unwrap();
        assert_eq!(row["due"], true, "{row}");
        let detail = row["detail"].as_str().unwrap();
        assert!(
            detail.contains(
                "waiting 5 min for the owner to answer approval a42: Bash git push origin main"
            ) && detail.contains("agentctl approve|deny lead a42"),
            "{detail}"
        );
    }

    #[test]
    fn a_headless_agent_that_finishes_with_a_verdict_is_child_done_and_without_one_idle() {
        let options = options();
        let mut state = WatchState::default();
        let done = crate::headless::watch::View {
            turn_completed_at: Some(100.0),
            last_outcome: Some("completed".to_owned()),
            last_text: vec![
                "Working on it.".to_owned(),
                "Summary:\n**DONE:** landed abc123".to_owned(),
            ],
            ..view_at(9, 100.0)
        };
        let row = update_episode(&mut state, &headless("idle", done), 110.0, &options).unwrap();
        assert_eq!(row["kind"], "child-done");
        assert_eq!(row["detail"], "turn 7: DONE:** landed abc123");
        assert_eq!(due_kinds(&state), vec!["child-done"]);
        let mut state = WatchState::default();
        let silent = crate::headless::watch::View {
            turn_completed_at: Some(100.0),
            last_outcome: Some("completed".to_owned()),
            last_text: vec!["I looked at it.".to_owned()],
            ..view_at(9, 100.0)
        };
        let row = update_episode(
            &mut state,
            &headless("idle", silent.clone()),
            500.0,
            &options,
        )
        .unwrap();
        assert_eq!(
            (row["kind"].as_str(), row["due"].as_bool()),
            (Some("idle-no-verdict"), Some(false))
        );
        let row = update_episode(&mut state, &headless("idle", silent), 1_001.0, &options).unwrap();
        assert_eq!(
            row["due"], true,
            "timed from the turn's end, not from the first pass: {row}"
        );
        // An agent that was never sent anything is idle legitimately.
        let mut state = WatchState::default();
        let fresh = Observation {
            has_delivered: false,
            ..headless("idle", view_at(2, 0.0))
        };
        assert!(update_episode(&mut state, &fresh, 5_000.0, &options).is_none());
    }

    #[test]
    fn a_failed_headless_turn_is_an_api_error_naming_its_class() {
        // #3091: not idle-no-verdict saying "ended error", and not a
        // verdict an earlier message carried.
        let options = options();
        let mut state = WatchState::default();
        let failed = crate::headless::watch::View {
            turn_completed_at: Some(100.0),
            last_outcome: Some("error".to_owned()),
            last_error: Some(json!({"class": "rate_limit", "kind": "modelError",
                "http_status": 429, "retryable": true,
                "message": "model failed after 2 attempts: API error 429 slow down"})),
            last_text: vec!["DONE: earlier".to_owned()],
            ..view_at(9, 100.0)
        };
        let row = update_episode(&mut state, &headless("idle", failed), 1_001.0, &options).unwrap();
        assert_eq!(row["kind"], "api-error", "{row}");
        let detail = row["detail"].as_str().unwrap();
        assert!(
            detail.contains("rate_limit HTTP 429, retryable"),
            "{detail}"
        );
    }

    #[test]
    fn a_headless_coordinators_typed_failure_reaches_the_health_sweep() {
        // #3091 review: the designated coordinator got no headless
        // view, so a standing one failing every turn raised nothing.
        let failed = crate::headless::watch::View {
            turn_completed_at: Some(100.0),
            last_outcome: Some("error".to_owned()),
            last_error: Some(json!({"class": "quota", "kind": "modelError",
                "retryable": false, "message": "usage exhausted"})),
            ..view_at(9, 100.0)
        };
        let mut coordinator = headless("idle", failed);
        coordinator.standing = true;
        let row = health_row(&coordinator, true, 200.0);
        assert_eq!(row["verdict"], "failure-typed", "{row}");
        assert_eq!(row["turn_error"]["kind"], "quota", "{row}");
        assert_eq!(row["proof"]["typed_error"], true, "{row}");
        // A clean headless coordinator is proved by its log, not unproven.
        let clean = headless("idle", view_at(9, 100.0));
        assert_ne!(health_row(&clean, true, 200.0)["verdict"], "unproven");
    }

    #[test]
    fn an_unreadable_headless_log_proves_nothing_and_freezes_the_episode() {
        // #3091 review: an empty default view counted as proof, and
        // the episode detail carried the provider's text raw.
        let unreadable = crate::headless::watch::View {
            unreadable: Some("events/9.jsonl is not a regular file".to_owned()),
            ..Default::default()
        };
        let row = health_row(&headless("idle", unreadable.clone()), true, 200.0);
        assert_eq!(row["verdict"], "unproven", "{row}");
        assert!(row["headless_unreadable"].is_string(), "{row}");
        let mut state = WatchState::default();
        assert!(update_episode(
            &mut state,
            &headless("idle", unreadable),
            1_001.0,
            &options()
        )
        .is_none());
        let hostile = crate::headless::watch::View {
            turn_completed_at: Some(100.0),
            last_outcome: Some("error".to_owned()),
            last_error: Some(
                json!({"class": format!("\u{1b}]52;c;x\u{7}{}", "k".repeat(500)),
                "message": format!("bad \u{1b}[31m\n{}", "m ".repeat(2000))}),
            ),
            ..view_at(9, 100.0)
        };
        let row =
            update_episode(&mut state, &headless("idle", hostile), 1_001.0, &options()).unwrap();
        let detail = row["detail"].as_str().unwrap();
        assert!(!detail.chars().any(char::is_control), "{detail:?}");
        assert!(detail.len() < 700, "unbounded: {}", detail.len());
    }

    #[test]
    fn headless_queues_dead_wrappers_and_long_turns_are_reported() {
        let options = options();
        // Input queued while the wrapper sits idle: due after the dead threshold.
        let mut state = WatchState::default();
        let mut waiting = headless("idle", view_at(3, 0.0));
        waiting.backlog.waiting = 2;
        waiting.backlog.deliverable = 2;
        waiting.backlog.oldest_waiting_seconds = Some(400.0);
        let row = update_episode(&mut state, &waiting, 1_000.0, &options).unwrap();
        assert_eq!(
            (row["kind"].as_str(), row["due"].as_bool()),
            (Some("stalled"), Some(true)),
            "{row}"
        );
        assert!(row["detail"]
            .as_str()
            .unwrap()
            .contains("2 input(s) queued"));
        // A turn past --turn-minutes with input queued behind it.
        let mut state = WatchState::default();
        let mut long = headless(
            "working",
            crate::headless::watch::View {
                busy_since: Some(0.0),
                ..view_at(5, 7_100.0)
            },
        );
        long.backlog.waiting = 1;
        long.backlog.oldest_waiting_seconds = Some(60.0);
        let row = update_episode(&mut state, &long, 7_300.0, &options).unwrap();
        assert_eq!(
            (row["kind"].as_str(), row["due"].as_bool()),
            (Some("turn-queued"), Some(true)),
            "{row}"
        );
        // A dead wrapper is gone, and starting or stopped agents are left alone.
        let mut state = WatchState::default();
        let dead = Observation {
            status: "gone".to_owned(),
            headless: None,
            detail: "the headless wrapper is not running".to_owned(),
            ..headless("gone", view_at(1, 0.0))
        };
        update_episode(&mut state, &dead, 0.0, &options);
        let row = update_episode(&mut state, &dead, 301.0, &options).unwrap();
        assert_eq!(
            (row["kind"].as_str(), row["due"].as_bool()),
            (Some("dead"), Some(true))
        );
        let mut state = WatchState::default();
        assert!(update_episode(
            &mut state,
            &headless("starting", view_at(1, 0.0)),
            9_999.0,
            &options
        )
        .is_none());
    }

    #[test]
    fn incomplete_queue_scans_are_named_by_the_findings_that_fire() {
        // #3046: errors alone make no new episode, and a finding that fires for proved
        // input (or a takeover) does not call its counts complete.
        let options = options();
        let damaged = |waiting: usize, deliverable: usize| crate::turn_state::Backlog {
            waiting,
            deliverable,
            oldest_waiting_seconds: Some(400.0),
            errors: vec!["cannot read queued message a.json".to_owned()],
            ..crate::turn_state::Backlog::default()
        };
        let mut state = WatchState::default();
        let mut waiting = headless("idle", view_at(3, 0.0));
        waiting.backlog = damaged(2, 2);
        let row = update_episode(&mut state, &waiting, 1_000.0, &options).unwrap();
        assert!(
            row["detail"]
                .as_str()
                .unwrap()
                .contains("queue scan incomplete: cannot read queued message a.json"),
            "{row}"
        );
        let mut state = WatchState::default();
        let mut long = headless(
            "working",
            crate::headless::watch::View {
                busy_since: Some(0.0),
                ..view_at(5, 7_100.0)
            },
        );
        long.backlog = damaged(1, 1);
        let row = update_episode(&mut state, &long, 7_300.0, &options).unwrap();
        assert_eq!(row["kind"], "turn-queued");
        assert!(
            row["detail"]
                .as_str()
                .unwrap()
                .contains("queue scan incomplete:"),
            "{row}"
        );
        let mut state = WatchState::default();
        let mut over = headless("taken-over", view_at(5, 0.0));
        over.backlog = damaged(0, 0);
        let row = update_episode(&mut state, &over, 1_000.0, &options).unwrap();
        assert!(
            row["detail"]
                .as_str()
                .unwrap()
                .contains("queue scan incomplete:"),
            "{row}"
        );
        // Damage beside an agent never sent anything is no episode of its own.
        let mut state = WatchState::default();
        let mut fresh = Observation {
            has_delivered: false,
            ..headless("idle", view_at(2, 0.0))
        };
        fresh.backlog = damaged(0, 0);
        assert!(update_episode(&mut state, &fresh, 5_000.0, &options).is_none());
    }

    #[test]
    fn a_phantom_queue_never_auto_interrupts_and_a_proved_one_names_its_damage() {
        let options = auto_options();
        let backlog = |deliverable: usize| crate::turn_state::Backlog {
            waiting: deliverable,
            deliverable,
            errors: vec!["cannot read queued message a.json".to_owned()],
            ..crate::turn_state::Backlog::default()
        };
        let round = || {
            vec![
                Observation {
                    backlog: backlog(1),
                    ..working("lane-a", CODEX_AFTER, idle_harness())
                },
                Observation {
                    backlog: backlog(0),
                    ..working("phantom", CODEX_AFTER, idle_harness())
                },
            ]
        };
        let mut probe = ScriptedProbe(vec![round(), round(), round()]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        for now in [0.0, 1_800.0, 3_700.0] {
            pass(&mut probe, &mut notifier, &mut state, now, &options);
        }
        assert_eq!(notifier.interrupted, ["lane-a"], "{:?}", notifier.sent);
        let text = notifier
            .sent
            .iter()
            .map(|(_, text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("queue scan incomplete: cannot read queued message a.json"),
            "{text}"
        );
    }

    /// A probe for status-file requests (#862 watch-status-requests): fixed observations, the
    /// requests open now, the designated coordinator, and how many waits a file change ends.
    struct StatusProbe {
        observations: Vec<Observation>,
        open: Vec<status_requests::OpenRequest>,
        designated: Option<String>,
        changes: usize,
        skipped: Vec<BTreeSet<String>>,
        /// Agents whose delivery lock has been waited on for 700 s.
        jammed: Vec<String>,
        /// Agents the scan could not prove (#3042).
        problems: Vec<status_requests::ScanProblem>,
        /// A whole configuration or listing failure, when one stands.
        failure: Option<String>,
    }

    impl StatusProbe {
        fn new(open: Vec<status_requests::OpenRequest>) -> Self {
            Self {
                observations: Vec::new(),
                open,
                designated: None,
                changes: 0,
                skipped: Vec::new(),
                jammed: Vec::new(),
                problems: Vec::new(),
                failure: None,
            }
        }
    }

    impl Probe for StatusProbe {
        fn observe(&mut self) -> Result<Vec<Observation>> {
            Ok(self.observations.clone())
        }

        fn designated_coordinator(&mut self) -> Option<String> {
            self.designated.clone()
        }

        fn delivery_waits(&mut self) -> Vec<(String, Value)> {
            self.jammed
                .iter()
                .map(|agent| {
                    let report = json!({
                        "holder": {"pid": 11, "command": "agentctl send"},
                        "waiters": [{"pid": 22, "waiting_seconds": 700.0, "command": "agentctl send"}],
                    });
                    (agent.clone(), report)
                })
                .collect()
        }

        fn status_requests(
            &mut self,
            skip: &BTreeSet<String>,
            _now: f64,
        ) -> std::result::Result<Option<StatusRequests>, String> {
            self.skipped.push(skip.clone());
            if let Some(error) = &self.failure {
                return Err(error.clone());
            }
            Ok(Some(StatusRequests {
                config: serde_json::from_str(r#"{"status_files": "temp/{agent}-status.md"}"#)
                    .expect("config"),
                open: self.open.clone(),
                problems: self.problems.clone(),
            }))
        }

        fn wait_for_status_change(&mut self, clock: &dyn Clock, duration: Duration) -> bool {
            if self.changes > 0 && duration >= Duration::from_secs(10) {
                self.changes -= 1;
                clock.sleep(Duration::from_secs(10));
                return true;
            }
            clock.sleep(duration);
            false
        }
    }

    fn status_request(agent: &str, heading: &str) -> status_requests::OpenRequest {
        status_requests::OpenRequest {
            agent: agent.to_owned(),
            path: PathBuf::from(format!("/team/temp/{agent}-status.md")),
            heading: heading.to_owned(),
            heading_hash: format!("{:012x}", stable_hash(heading) & 0xffff_ffff_ffff),
            line: 3,
            age_minutes: 2,
            age_source: "heading",
        }
    }

    /// The digests carrying a status request a notifier was sent:
    /// (recipient, text, message ID).
    fn status_pages(notifier: &RecordingNotifier) -> Vec<(String, String, String)> {
        notifier
            .sent
            .iter()
            .filter(|(_, text, _)| text.contains("Status request waiting for you"))
            .cloned()
            .collect()
    }

    #[test]
    fn an_unknown_agent_keeps_its_paging_state_while_known_agents_page_and_close() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let lane = status_request("lane", "lane ask COORDINATOR_RESPOND_PLEASE");
        let closed = status_request("other", "other ask COORDINATOR_RESPOND_PLEASE");
        let fresh = status_request("fresh", "fresh ask COORDINATOR_RESPOND_PLEASE");
        for request in [&lane, &closed] {
            status_requests::record_page(&mut state.status_pages, request, 1_000.0);
            state.pending_status.push(PendingStatusPage {
                request: request.key(),
                agent: request.agent.clone(),
                heading: request.heading.clone(),
                detail: format!(
                    "Status request waiting for you (still open): {} asks: {}",
                    request.agent, request.heading
                ),
                pages_before: 1,
                due_at: 1_000.0,
                recipient: None,
                redirected: false,
            });
            state.status_digests.insert(
                request.key(),
                StatusDigest {
                    recipient: "coordinator".to_owned(),
                    message_id: format!("digest-{}", request.agent),
                },
            );
        }
        let mut probe = StatusProbe::new(vec![fresh.clone()]);
        probe.problems = vec![status_requests::ScanProblem {
            agent: "lane".to_owned(),
            error: "cannot read /team/temp/lane-status.md: Permission denied".to_owned(),
        }];
        // A whole failure first: no configuration or agent set was
        // proved, so nothing moves at all.
        probe.failure = Some("cannot list registry/agents: Permission denied".to_owned());
        let row = report_status_requests(
            &mut probe,
            &mut notifier,
            &mut state,
            &BTreeSet::new(),
            2_000.0,
            &options,
        );
        assert_eq!(
            row,
            json!({"error": "cannot list registry/agents: Permission denied"})
        );
        assert_eq!(state.status_pages.len(), 2);
        assert_eq!(state.pending_status.len(), 2);
        assert_eq!(state.status_digests.len(), 2);
        assert!(notifier.sent.is_empty());

        // Partial: the unknown agent keeps its record, pending page and
        // digest, the known closure loses all three, and the known new
        // request is owed its page.
        probe.failure = None;
        let row = report_status_requests(
            &mut probe,
            &mut notifier,
            &mut state,
            &BTreeSet::new(),
            2_000.0,
            &options,
        );
        assert_eq!(row["errors"][0]["agent"], "lane", "{row}");
        assert!(
            row["waiting"]
                .as_str()
                .unwrap_or_default()
                .starts_with("incomplete: 1 waiting: fresh"),
            "{row}"
        );
        assert_eq!(row["pages"][0]["agent"], "fresh", "{row}");
        assert!(state.status_pages.contains_key(&lane.key()));
        assert!(!state.status_pages.contains_key(&closed.key()));
        let pending: Vec<&str> = state
            .pending_status
            .iter()
            .map(|page| page.agent.as_str())
            .collect();
        assert!(pending.contains(&"lane"), "{pending:?}");
        assert!(pending.contains(&"fresh"), "{pending:?}");
        assert!(!pending.contains(&"other"), "{pending:?}");
        assert!(state.status_digests.contains_key(&lane.key()));
        assert!(!state.status_digests.contains_key(&closed.key()));
        // And the known page really goes when the pass flushes.
        flush_notices(&mut state, &mut notifier, 2_000.0, &options);
        assert!(
            notifier
                .sent
                .iter()
                .any(|(_, text, _)| text.contains("fresh ask")),
            "{:?}",
            notifier.sent
        );
        assert!(
            !notifier
                .sent
                .iter()
                .any(|(_, text, _)| text.contains("other ask")),
            "{:?}",
            notifier.sent
        );
        // A complete scan carries no `errors` at all.
        probe.problems.clear();
        let row = report_status_requests(
            &mut probe,
            &mut notifier,
            &mut state,
            &BTreeSet::new(),
            2_100.0,
            &options,
        );
        assert!(row.get("errors").is_none(), "{row}");
    }

    #[test]
    fn a_status_request_pages_once_again_after_the_repage_interval_and_stops_when_answered() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let ask = status_request(
            "lane",
            "2026-11-05 09:00 ET land A0 COORDINATOR_RESPOND_PLEASE",
        );
        // The same request read twice in one pass is one request.
        let mut probe = StatusProbe::new(vec![ask.clone(), ask.clone()]);
        probe.designated = Some("coordinator".to_owned());
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        let pages = status_pages(&notifier);
        assert_eq!(pages.len(), 1, "{report}");
        let (to, text, first_id) = &pages[0];
        assert_eq!(to, "coordinator");
        assert!(
            text.contains("lane asks in /team/temp/lane-status.md line 3"),
            "{text}"
        );
        assert!(text.contains("land A0"), "{text}");
        assert!(text.contains("every 30 minutes"), "{text}");
        assert_eq!(
            report["status_requests"]["pages"][0]["reason"], "new",
            "{report}"
        );
        // #1157 and #3014: the digest expires on the batch rule and never
        // supersedes, so it cannot discard another lane's notice; a
        // repage waits while this copy is proved still queued instead.
        assert_eq!(notifier.expiring.len(), 1, "{:?}", notifier.expiring);
        assert_eq!(notifier.expiring[0].1, Some(Duration::from_secs(3600)));
        assert_eq!(notifier.expiring[0].2, None, "{:?}", notifier.expiring);
        // The designated coordinator's own status file is never read
        // for requests. Nobody designated would skip nobody, because
        // the configured name is the sink alone.
        assert!(probe.skipped[0].contains("coordinator"));
        // Later passes inside the interval page nothing.
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_900.0, &options);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 2_799.0, &options);
        assert_eq!(status_pages(&notifier).len(), 1);
        // Thirty minutes on, still open: paged again, under a new message ID.
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 2_800.0, &options);
        let pages = status_pages(&notifier);
        assert_eq!(pages.len(), 2, "{report}");
        assert_ne!(&pages[1].2, first_id);
        assert_eq!(
            report["status_requests"]["pages"][0]["reason"],
            "still open"
        );
        // Edited to an answered form, the request is gone from the scan: no more pages, and its
        // record goes.
        probe.open.clear();
        watch_agents_once(&mut probe, &mut notifier, &mut state, 6_000.0, &options);
        assert_eq!(status_pages(&notifier).len(), 2);
        assert!(state.status_pages.is_empty());
        // A new request is paged as new.
        probe.open = vec![status_request("lane", "land A1 COORDINATOR_RESPOND_PLEASE")];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 6_100.0, &options);
        assert_eq!(status_pages(&notifier).len(), 3);
    }

    #[test]
    fn a_page_queued_before_a_crash_is_sent_again_under_the_same_message_id() {
        let options = options();
        let mut notifier = RecordingNotifier::default();
        let mut probe = StatusProbe::new(vec![status_request(
            "lane",
            "ask COORDINATOR_RESPOND_PLEASE",
        )]);
        // Two watchers from the same saved state, as a restart after the queue took the page
        // but before the state was saved: the queue sees one ID twice and keeps one.
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut WatchState::default(),
            1_000.0,
            &options,
        );
        watch_agents_once(
            &mut probe,
            &mut notifier,
            &mut WatchState::default(),
            1_005.0,
            &options,
        );
        let pages = status_pages(&notifier);
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].2, pages[1].2);
    }

    #[test]
    fn an_agent_going_idle_with_an_open_request_pages_at_once() {
        let options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = StatusProbe::new(vec![status_request(
            "lane",
            "ask COORDINATOR_RESPOND_PLEASE",
        )]);
        probe.observations = vec![observation("lane", "working", None)];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_300.0, &options);
        assert_eq!(status_pages(&notifier).len(), 1);
        // Working to idle, ten minutes after the first page and well inside the interval.
        probe.observations = vec![observation("lane", "idle", None)];
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_600.0, &options);
        assert_eq!(status_pages(&notifier).len(), 2, "{report}");
        assert_eq!(
            report["status_requests"]["pages"][0]["reason"],
            "agent went idle with it open"
        );
        // Still idle is no transition.
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_700.0, &options);
        assert_eq!(status_pages(&notifier).len(), 2);
        // Idle without an open request pages nothing.
        probe.open.clear();
        probe.observations = vec![observation("lane", "working", None)];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_800.0, &options);
        probe.observations = vec![observation("lane", "idle", None)];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_900.0, &options);
        assert_eq!(status_pages(&notifier).len(), 2);
    }

    #[test]
    fn a_status_page_never_queues_behind_a_jammed_coordinator() {
        let mut options = options();
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = StatusProbe::new(vec![status_request(
            "lane",
            "ask COORDINATOR_RESPOND_PLEASE",
        )]);
        // The registry's designated coordinator is told, after a handover too.
        probe.designated = Some("coord2".to_owned());
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_000.0, &options);
        assert_eq!(status_pages(&notifier)[0].0, "coord2");
        // Its deliveries jammed: the page goes to the fallback instead (#844 routing).
        probe.jammed = vec!["coord2".to_owned()];
        options.notice_fallback = vec!["liaison".to_owned()];
        probe.open = vec![status_request("lane", "second COORDINATOR_RESPOND_PLEASE")];
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_100.0, &options);
        assert_eq!(status_pages(&notifier)[1].0, "liaison");
        // Nobody left to tell: the owner's alarm, and nothing queued behind the jam.
        probe.jammed.push("liaison".to_owned());
        probe.open = vec![status_request("lane", "third COORDINATOR_RESPOND_PLEASE")];
        let report = watch_agents_once(&mut probe, &mut notifier, &mut state, 1_200.0, &options);
        assert_eq!(status_pages(&notifier).len(), 2, "{report}");
        assert_eq!(notifier.alarms.len(), 1, "{report}");
        assert!(
            notifier.alarms[0].1.contains("third"),
            "{:?}",
            notifier.alarms
        );
        // The alarm counts as the page: it repeats only at the re-page interval.
        watch_agents_once(&mut probe, &mut notifier, &mut state, 1_300.0, &options);
        assert_eq!(notifier.alarms.len(), 1);
    }

    #[test]
    fn a_status_file_change_between_passes_pages_before_the_next_pass() {
        let mut options = options();
        options.interval = Duration::from_secs(600);
        let clock = SteppedClock {
            now: std::cell::Cell::new(0.0),
            slept: std::cell::RefCell::new(Vec::new()),
        };
        let mut state = WatchState::default();
        let mut notifier = RecordingNotifier::default();
        let mut probe = StatusProbe::new(vec![status_request(
            "lane",
            "ask COORDINATOR_RESPOND_PLEASE",
        )]);
        probe.changes = 1;
        between_passes(
            &mut probe,
            &mut notifier,
            &clock,
            &mut state,
            None,
            &options,
        );
        let pages = status_pages(&notifier);
        assert_eq!(pages.len(), 1);
        // Paged 10 s in, when the file changed; the wait then ran out the interval.
        assert_eq!(
            state
                .status_pages
                .values()
                .next()
                .map(|page| page.first_paged),
            Some(10.0)
        );
        assert_eq!(clock.now(), 600.0);
        assert_eq!(*clock.slept.borrow(), [10, 590]);
    }
}
