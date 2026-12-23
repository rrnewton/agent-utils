//! The queue loop: build candidates, validate them concurrently, land green ones in order,
//! search red ones on their failed tests only, eject culprits, and record what every landing was
//! validated with.
//!
//! Invariants:
//! * The base only ever moves to a commit whose exact tree was validated (by the batch's own run,
//!   or by a remainder run after an ejection). Landing re-checks the base first; if it moved, the
//!   batch is rebuilt on the new base and validated again. The per-change `command` driver lands
//!   one change per batch unless `land.allow_batches` explicitly accepts unvalidated
//!   intermediate trees.
//! * A culprit search never runs the whole suite: every probe runs only the failed tests. The
//!   remainder of a batch reruns the failed tests, the tests the batch run did not see pass
//!   (skipped or unreported), and the tests the selection policy says the removed change
//!   affected, within the batch's own selection.
//! * With same-commit confirmation on (`validator.confirm_reruns`), a conclusion that blames a
//!   change or the base needs the failure seen twice, and a failure that does not reproduce is
//!   recorded as flaky, never blamed. The one exception is a red run whose every failure the
//!   validator names a deterministic check (`RERUN-EXEMPT:`): a rerun of the same tree cannot
//!   change that answer, so one sighting confirms it. With it off (the default), every first
//!   red is the verdict: retries belong in the validator, not in an outer loop here. A red batch
//!   of several changes is then split instead of searched: each change goes back as a batch of
//!   its own and stays alone in every later plan of the run. `validator.split_red_batches` splits
//!   with confirmation on too, so only a single change's red is confirmed before it is blamed.
//! * Every landing records its selection, policy and scope; a focused landing leaves an
//!   obligation that only a green complete run discharges.
//!
//! The window is rolling (a dependent pipeline): up to `window` batches validate at once, each
//! on top of the one before; when the head lands, the next batch starts at once. A red head
//! cancels everything behind it. A red batch behind the head waits for its turn to be decided,
//! but the batches built on it are cancelled when its result comes, it gives up its place in the
//! window, and later batches are built beneath it. The window grows by one per landed batch up
//! to `max_depth` and halves per red batch searched or decided alone (AIMD), never below one; a
//! split leaves it.
//!
//! A run holds the writer lock for its whole length, so `submit`, `withdraw` and `retry` record
//! their requests instead (see [`crate::intake`]). While a batch is in flight the run takes in
//! the requests for changes it has not started, and plans them on top of the last batch in
//! flight, so a free slot does not wait for the run to end.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::git::{Combined, Git};
use crate::model::{
    now, Discharge, HeldCandidate, HeldChange, Item, ItemStatus, KeptValidation, Obligation, Plan,
    Ruling,
};
use crate::ops::{self, repo};
use crate::plan::short;
use crate::state::{write_json, Config, Lock, State};
use crate::tests::{Outcome, Scope, Selection, TestId, TestResult, TestResults, ValidationClaim};
use crate::validate::{from_config, Chosen, ProbeObservation, Ran, Validator};

/// How a run behaves.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Build candidates and compute selections, then stop: no validation, no landing, no state
    /// changes.
    pub dry_run: bool,
    /// Validate and search for real, but land on a simulated base instead of the real one, and
    /// change no item or obligation.
    pub shadow: bool,
    /// Override the configured speculative depth (initial window and probe width).
    pub depth: Option<usize>,
    /// Override the configured maximum window (`max_depth`).
    pub max_depth: Option<usize>,
    /// Override the configured maximum batch size.
    pub max_batch: Option<usize>,
    /// Stop starting new batches after this many (0 = drain the plan).
    pub max_batches: usize,
    /// After the queue drains, discharge open obligations with one complete run.
    pub widen: bool,
    /// Do not echo events to stderr.
    pub quiet: bool,
    /// First drain the peer queues whose changes this queue's changes require.
    pub with_peers: bool,
    /// Override `validator.offload` (`off`, `compare` or `decide`).
    pub offload: Option<String>,
    /// The `serve` daemon running this run: once a drain of it is requested, the run finishes
    /// the validations in flight and starts no new one (see [`crate::drain`]).
    pub drain_pid: Option<u32>,
    /// Where the run keeps the batches it is validating or deciding now, in order (the serve
    /// heartbeat's window): what the run built, not the plan, which still names changes the
    /// run skips.
    pub window: Option<Arc<Mutex<Vec<Vec<i64>>>>>,
    /// Shared `stopping: ...` line the serve heartbeat shows while the run is
    /// parked after a stop decision (see [`Runner::log_stopped`]).
    pub stopping: Option<Arc<Mutex<String>>>,
    /// How often a run with a batch in flight looks for requests recorded while it holds the
    /// queue ([`INTAKE_POLL`] when unset).
    pub intake_poll: Option<Duration>,
    /// How long the run keeps taking in recorded requests ([`INTAKE_FOR`] when unset).
    /// `serve --intake-for-secs` sets it; tests shorten it so the tail rule past the
    /// window (see [`Runner::takes_intake`]) is reachable without waiting two hours.
    pub intake_for: Option<Duration>,
    /// Wait at the end of the run for the work it left beside it: the pull requests it landed
    /// to close (see [`Closer`]) and the suspect-flake reruns it asked for
    /// ([`crate::suspect`]). A one-shot run, whose process ends with it. Under `serve` that
    /// work goes on beside the next run, which acts on its results.
    pub wait_for_background: bool,
}

/// How long a suspect-flake hold outlasts its rerun's wall limit before it expires and
/// re-queues the change (the rerun's checkout and admission come first).
const SUSPECT_HOLD_MARGIN: Duration = Duration::from_secs(15 * 60);

/// How often a run with a batch in flight looks for recorded requests, unless
/// [`RunOptions::intake_poll`] says otherwise.
pub const INTAKE_POLL: Duration = Duration::from_secs(15);

/// Wait at most `poll` for one validation result. A timeout is `Ok(None)`
/// (the caller falls through to deciding stored heads), but a stop request
/// that arrived while waiting is an error on the timeout branch too, so a
/// SIGTERM with no result pending stops the run at the next poll instead
/// of being ignored until a result arrives.
fn wait_for_result<T>(rx: &mpsc::Receiver<T>, poll: Duration) -> Result<Option<T>, String> {
    wait_for_result_stoppable(rx, poll, crate::interrupt::requested)
}

/// [`wait_for_result`] with its stop predicate given, so tests can drive
/// the timeout branch without raising a process-wide signal flag.
fn wait_for_result_stoppable<T>(
    rx: &mpsc::Receiver<T>,
    poll: Duration,
    stop_requested: impl Fn() -> bool,
) -> Result<Option<T>, String> {
    match rx.recv_timeout(poll) {
        Ok(message) => Ok(Some(message)),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if stop_requested() {
                // The same wording `interrupt::check` gives the flag.
                return Err(
                    "interrupted by a stop request before waiting for a                      validation result; no verdict, the changes stay queued"
                        .to_owned(),
                );
            }
            Ok(None)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("validation channel closed".to_owned()),
    }
}

/// How long a run keeps taking in recorded requests. After that it finishes the batches in
/// flight and ends, so the next run reloads the configuration and the validator's tools.
pub const INTAKE_FOR: Duration = Duration::from_secs(2 * 3600);

/// Donor validators for this run (offload `compare` or `decide`).
struct Donors {
    store: crate::donor::Store,
    mode: crate::state::Offload,
    /// Tool identity computed on this host when the run started; replaced
    /// when the validator is reloaded at plan-intake (#1050).
    tool: Mutex<crate::donor::ToolIdentity>,
    /// Jobs this run published and has not settled yet: (job id, candidate commit).
    published: Mutex<Vec<(String, String)>>,
}

/// What a peer queue's run did, when `--with-peers` drained it first.
#[derive(Clone, Debug, Serialize)]
pub struct PeerRun {
    /// Peer name.
    pub peer: String,
    /// The peer's run ID (its report is in the peer's state directory).
    pub run: String,
    /// Changes the peer landed.
    pub landed: Vec<i64>,
    /// Changes the peer ejected.
    pub ejected: Vec<i64>,
    /// Why the peer's run stopped early, if it did.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stopped: String,
}

/// One validated-and-landed (or simulated) batch.
#[derive(Clone, Debug, Serialize)]
pub struct Landed {
    /// Changes landed, in order.
    pub prs: Vec<i64>,
    /// Base commit after landing.
    pub tip: String,
    /// What validated this exact tree.
    pub claim: ValidationClaim,
    /// Validation IDs whose results were used.
    pub validations: Vec<usize>,
    /// Tests that failed once and passed on rerun (never hidden).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub flaky: BTreeSet<TestId>,
    /// Set when only part of a batch landed (a per-change driver stopped midway).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// RFC 3339 UTC landing time.
    pub at: String,
}

/// One ejected change.
#[derive(Clone, Debug, Serialize)]
pub struct Ejection {
    /// Change number.
    pub pr: i64,
    /// Stable kind: `failed-tests`, `conflict`, `regeneration` (generator
    /// ran but its output was unacceptable) or `regeneration-build`
    /// (the generator command itself failed to run or exited non-zero).
    pub kind: String,
    /// Human explanation.
    pub reason: String,
    /// Failed tests, for `failed-tests`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<TestId>,
    /// Failure classes of the failed tests (from `classify`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub classes: Vec<String>,
    /// Report file.
    pub report: PathBuf,
    /// The red validation whose culprit search named this change; absent for other kinds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_by: Option<usize>,
}

/// One batch deferred after a validation refusal: still queued, retry after backoff.
#[derive(Clone, Debug, Serialize)]
pub struct Deferred {
    /// Changes deferred, in order.
    pub prs: Vec<i64>,
    /// Why validation was refused (exit status / marker).
    pub reason: String,
    /// RFC 3339 UTC time before which validation should not be retried.
    pub retry_after: String,
    /// Refusal count recorded on the changes after this deferral.
    pub refusals: u32,
    /// Changes that reached `validator.max_deferrals` with this deferral: escalated to their
    /// owner and held until `merge-queue retry`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalated: Vec<i64>,
}

/// One validation the run performed.
#[derive(Clone, Debug, Deserialize)]
pub struct ValidationRecord {
    /// Sequence number within the run.
    pub id: usize,
    /// `batch`, `probe`, `remainder` or `widen`.
    pub purpose: String,
    /// Changes on top of the parent, in order.
    pub prs: Vec<i64>,
    /// Commit validated.
    pub commit: String,
    /// Selection run.
    pub selection: Selection,
    /// Policy that chose it.
    pub policy: String,
    /// Tests run beyond the complete suite (see [`Chosen::extra`]).
    #[serde(default)]
    pub extra: BTreeSet<TestId>,
    /// Full sparse per-test results (outcome map, durations, log pointers
    /// and the unattributed flag). This is the stored truth; `green` and
    /// `failed` below are derived from it, never stored.
    pub results: TestResults,
    /// Runner exit status (`None` when killed by the timeout).
    pub exit: Option<i32>,
    /// Runner log file.
    pub log: PathBuf,
    /// Whether admission refused to run it (exit 75 / `COULD_NOT_RUN`). A refusal is
    /// neither green nor red and attributes no failed test.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
    /// Whether the queue cancelled it (its candidate was discarded).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    /// Failure classes of the failed tests (from `classify`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub classes: Vec<String>,
    /// Start time in milliseconds after the run began.
    pub start_ms: u64,
    /// Wall time in milliseconds.
    pub elapsed_ms: u64,
    /// Directory with the log and results.
    pub dir: PathBuf,
    /// The commit the changes were combined onto (empty in records from older builds).
    #[serde(default)]
    pub parent: String,
    /// A batch's place in the speculation window.
    #[serde(default)]
    pub speculation: Option<Speculation>,
    /// CPU time in milliseconds, when it could be read.
    #[serde(default)]
    pub cpu_ms: Option<u64>,
    /// The donor that ran it (`NAME@HOST`); absent when it ran here.
    #[serde(default)]
    pub donor: Option<String>,
    /// The queue stopped it early at a streamed deterministic failure (absent in records
    /// from older builds).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub early_red: bool,
}

impl ValidationRecord {
    /// Whether it was green (derived). A refusal/cancel is never green.
    pub fn green(&self) -> bool {
        !self.cancelled && !self.refused && self.exit == Some(0) && self.results.green()
    }

    /// Failed test IDs (derived). Unattributed runs report none; their
    /// `results.unattributed` flag carries that fact.
    pub fn failed(&self) -> Vec<TestId> {
        if self.cancelled || self.refused {
            return Vec::new();
        }
        self.results.failed().into_iter().collect()
    }

    /// Full failed results (outcome/duration/log) in ID order.
    pub fn failed_results(&self) -> Vec<crate::tests::TestResult> {
        if self.cancelled || self.refused {
            return Vec::new();
        }
        self.results.failed_results()
    }
}

// Serialized form carries the persisted sparse `results` plus `green` /
// `failed` computed from it (derived, never stored), for report readers.
impl Serialize for ValidationRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("ValidationRecord", 20)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("purpose", &self.purpose)?;
        state.serialize_field("prs", &self.prs)?;
        state.serialize_field("commit", &self.commit)?;
        state.serialize_field("selection", &self.selection)?;
        state.serialize_field("policy", &self.policy)?;
        if !self.extra.is_empty() {
            state.serialize_field("extra", &self.extra)?;
        }
        state.serialize_field("results", &self.results)?;
        state.serialize_field("exit", &self.exit)?;
        state.serialize_field("log", &self.log)?;
        state.serialize_field("green", &self.green())?;
        state.serialize_field("failed", &self.failed())?;
        if self.refused {
            state.serialize_field("refused", &self.refused)?;
        }
        if self.cancelled {
            state.serialize_field("cancelled", &self.cancelled)?;
        }
        if !self.classes.is_empty() {
            state.serialize_field("classes", &self.classes)?;
        }
        state.serialize_field("start_ms", &self.start_ms)?;
        state.serialize_field("elapsed_ms", &self.elapsed_ms)?;
        state.serialize_field("dir", &self.dir)?;
        if !self.parent.is_empty() {
            state.serialize_field("parent", &self.parent)?;
        }
        if let Some(speculation) = &self.speculation {
            state.serialize_field("speculation", speculation)?;
        }
        if let Some(cpu_ms) = self.cpu_ms {
            state.serialize_field("cpu_ms", &cpu_ms)?;
        }
        if let Some(donor) = &self.donor {
            state.serialize_field("donor", donor)?;
        }
        if self.early_red {
            state.serialize_field("early_red", &self.early_red)?;
        }
        state.end()
    }
}

/// Summary of one run.
#[derive(Clone, Debug, Default, Serialize)]
pub struct RunReport {
    /// Run ID.
    pub run: String,
    /// `run`, `shadow`, `dry-run` or `widen`.
    pub mode: String,
    /// Base commit at start.
    pub base_start: String,
    /// Base commit at end.
    pub base_end: String,
    /// The plan the run started from.
    pub plan: Plan,
    /// Landed batches.
    pub landed: Vec<Landed>,
    /// Ejected changes.
    pub ejected: Vec<Ejection>,
    /// Changes returned to the queue for a later run (dependents of ejected changes).
    pub requeued: Vec<i64>,
    /// Batches deferred after a validation refusal (still queued, retry after backoff).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deferred: Vec<Deferred>,
    /// Changes skipped at batch construction (still queued), with the named reason.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recount_skips: Vec<RecountSkip>,
    /// Pin decreases changes declared and their batches accepted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pin_decreases: Vec<PinDecrease>,
    /// Pin removals changes declared and their batches accepted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pin_removals: Vec<PinRemoval>,
    /// Whole pin-table retirements changes declared and their batches accepted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pin_retirements: Vec<PinRetirement>,
    /// Pinned commits of other repositories resolved to the descendant (`pins`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pin_resolutions: Vec<crate::pins::Resolution>,
    /// Generated files regenerated on candidates.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub regenerated: Vec<Regeneration>,
    /// Requests recorded while the run held the queue that it applied before it ended, as
    /// `intake` lines.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub intake: Vec<String>,
    /// Peer queues drained first (`--with-peers`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peer_runs: Vec<PeerRun>,
    /// Batches that would have been validated (dry runs only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub would_validate: Vec<WouldValidate>,
    /// Every validation, in order.
    pub validations: Vec<ValidationRecord>,
    /// Obligations created by focused landings.
    pub obligations: Vec<String>,
    /// Why the run stopped early, if it did.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stopped: String,
    /// Wall time of the run in seconds.
    pub wall_s: f64,
    /// Sum of validation wall times in seconds.
    pub validation_s: f64,
    /// Most validations observed running at the same time.
    pub max_concurrent: usize,
    /// Window size each time a batch started (AIMD trace).
    pub windows: Vec<usize>,
    /// Changes landed per hour of wall time.
    pub prs_per_hour: f64,
}

/// A pin decrease a change declared and its batch accepted (see
/// [`crate::recount::DECREASE_TRAILER`]).
#[derive(Clone, Debug, Serialize)]
pub struct PinDecrease {
    /// Change that declared it.
    pub pr: i64,
    /// Pin name.
    pub pin: String,
    /// Occurrence index of the pin in file order.
    pub occurrence: usize,
    /// How much the pin went down.
    pub amount: u64,
    /// Why, as the trailer says.
    pub reason: String,
}

/// A pin removal a change declared and its batch accepted (see
/// [`crate::recount::REMOVAL_TRAILER`]).
#[derive(Clone, Debug, Serialize)]
pub struct PinRemoval {
    /// Change that declared it.
    pub pr: i64,
    /// Pin name or glob, as declared.
    pub pattern: String,
    /// Pin entries removed under this declaration.
    pub removed: usize,
    /// Why, as the trailer says.
    pub reason: String,
}

/// A pin-table retirement a change declared and its batch accepted (see
/// [`crate::recount::RETIRED_TRAILER`]).
#[derive(Clone, Debug, Serialize)]
pub struct PinRetirement {
    /// Change that declared it.
    pub pr: i64,
    /// Why, as the trailer says.
    pub reason: String,
}

/// One change skipped at batch construction (still queued).
#[derive(Clone, Debug, Serialize)]
pub struct RecountSkip {
    /// Change skipped.
    pub pr: i64,
    /// Named reason, e.g. `recount-pins refused: ...`.
    pub reason: String,
}

/// One regeneration of generated files on a candidate.
#[derive(Clone, Debug, Serialize)]
pub struct Regeneration {
    /// The change whose combination needed it.
    pub pr: i64,
    /// Generated paths that conflicted (empty when `regenerate.when` is `always`).
    pub conflicted: Vec<String>,
    /// Generated paths the command rewrote.
    pub rewritten: Vec<String>,
    /// The regeneration commit, or the unchanged tip when nothing was rewritten.
    pub commit: String,
    /// What the command said it did (its `merge-queue-note:` lines).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// The change a regeneration follows: the commit it was combined onto, its head, and the
/// commit its own edits start from (see `Runner::change_base`).
struct RegenChange {
    parent: String,
    head: String,
    base: String,
}

/// A batch a dry run would validate.
#[derive(Clone, Debug, Serialize)]
pub struct WouldValidate {
    /// Changes, in order.
    pub prs: Vec<i64>,
    /// Candidate commit.
    pub commit: String,
    /// Selection the policy chose.
    pub selection: Selection,
    /// Policy name.
    pub policy: String,
}

/// A candidate: `parent` plus `prs` combined in order.
///
/// `prefixes` holds the commit after each change, aligned with `prs`. Only
/// the final tip is regenerated eagerly in [`Runner::build`] (always under
/// `regenerate.when = always`, and under `when = conflict` whenever the batch
/// touched a generated file); earlier prefixes keep the raw combined tree,
/// whose generated files may be stale. A prefix is regenerated lazily, on
/// first use, by [`Runner::regenerated_prefix`] whenever the candidate's
/// batch could have left one stale, because probe validation and the
/// `validator.select` command both run in a checkout of the prefix and may
/// read generated files, so a stale prefix must never be validated or
/// selected from as-is.
#[derive(Clone, Debug)]
struct Candidate {
    prs: Vec<i64>,
    parent: String,
    tip: String,
    /// Commit after each change, aligned with `prs`.
    prefixes: Vec<String>,
    /// The base commit this batch is measured against (`MQ_BASE`): the
    /// parent for a root batch, the root's parent for a stacked one
    /// (#1111). Combining sets it to `parent`; the fill loop replaces
    /// it with the base of the flight a stacked batch stands on.
    base: String,
}

impl Candidate {
    /// Commit of the prefix with `i` changes (0 = parent).
    fn prefix(&self, i: usize) -> &str {
        if i == 0 {
            &self.parent
        } else {
            &self.prefixes[i - 1]
        }
    }
}

/// Changes that did not combine onto a candidate: number, kind (`conflict`,
/// `regeneration`, `regeneration-build` or `not-fast-forward`), and detail.
type Uncombined = Vec<(i64, &'static str, String)>;

/// Outcome of handling one batch.
enum BatchOutcome {
    /// Landed, or nothing left of the batch to land.
    Done,
    /// The base moved under the batch; these changes go back to the front of the queue.
    BaseMoved(Vec<i64>),
    /// Stop the queue; these changes go back to the front of the queue.
    Stop(String, Vec<i64>),
    /// Validation admission refused: the batch stays queued and is retried after backoff.
    /// Never an ejection and never a landing.
    Deferred(String, Vec<i64>),
    /// Like [`BatchOutcome::Deferred`] for an admission refusal, but the run goes on: the
    /// batches behind it are rebuilt on the base and refill the window in this run.
    RefusedDeferred(String),
    /// The candidate's changes were ejected at landing (a permanent push
    /// rule violation): nothing landed, the run goes on without them.
    Ejected(Vec<i64>),
    /// A change in the batch was withdrawn while it validated: nothing
    /// landed, the withdrawn changes leave the window (their recorded
    /// withdrawal is applied when the run ends), and the run goes on.
    Withdrawn(String),
}

/// The plan index a published job claims under (#1008, #1196
/// front-starve): the planned batch it exactly is, or, for a batch flight,
/// the planned batch it is a speculative prefix of. Prefix flights of a
/// multi-change batch otherwise record no index and claim behind every
/// indexed job, however early their flight sits.
fn plan_index_for(batches: &[Vec<i64>], job: &Job) -> Option<usize> {
    if let Some(index) = batches.iter().position(|batch| batch == &job.prs) {
        return Some(index);
    }
    if job.purpose != "batch" {
        return None;
    }
    batches
        .iter()
        .position(|batch| batch.len() >= job.prs.len() && batch[..job.prs.len()] == job.prs[..])
}

/// Worktree slots for concurrent validations, reused between candidates.
struct Slots {
    git: Git,
    dir: PathBuf,
    clean_ignored: bool,
    free: Mutex<Vec<usize>>,
    /// The lock file of each slot taken and not yet given back, held locked meanwhile
    /// ([`crate::serve::slot_lock_path`]).
    held: Mutex<BTreeMap<usize, std::fs::File>>,
}

impl Slots {
    fn new(git: Git, dir: PathBuf, width: usize, clean_ignored: bool) -> Self {
        Self {
            git,
            dir,
            clean_ignored,
            free: Mutex::new((0..width).rev().collect()),
            held: Mutex::new(BTreeMap::new()),
        }
    }

    fn take(&self) -> usize {
        loop {
            if let Some(slot) = lock(&self.free).pop() {
                if let Some(file) = self.lock_slot(slot) {
                    lock(&self.held).insert(slot, file);
                }
                return slot;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn give(&self, slot: usize) {
        // Dropping the file releases its lock.
        lock(&self.held).remove(&slot);
        lock(&self.free).push(slot);
    }

    /// Lock `slot`'s lock file for as long as the slot is taken: a slot keeps its checkout
    /// between validations, so this lock is how `status` tells a slot in use from an idle one.
    /// It only feeds that report, so a file that cannot be locked is `None`, never an error.
    fn lock_slot(&self, slot: usize) -> Option<std::fs::File> {
        std::fs::create_dir_all(&self.dir).ok()?;
        let path = crate::serve::slot_lock_path(&self.dir.join(format!("slot-{slot}")));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .ok()?;
        // A `status` probe holds a shared lock for an instant: retry for about a second.
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if fs2::FileExt::try_lock_exclusive(&file).is_ok() {
                return Some(file);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Check out `commit` in slot `slot`, reusing the worktree.
    fn checkout(&self, slot: usize, commit: &str) -> Result<PathBuf, String> {
        let path = self.dir.join(format!("slot-{slot}"));
        if path.join(".git").exists() {
            let wt = Git::new(&path);
            let clean = if self.clean_ignored {
                "-ffdxq"
            } else {
                "-ffdq"
            };
            if wt
                .run(&["checkout", "--quiet", "--detach", "--force", commit])
                .is_ok()
                && wt.run(&["clean", clean]).is_ok()
            {
                return Ok(path);
            }
        }
        self.git.add_worktree(&path, commit)?;
        Ok(path)
    }
}

/// The `MQ_PURPOSE` of a culprit-search probe at `prefix` of a batch of
/// `len` changes (#1377 mq-validator-purpose-env): only the base probe
/// may be mapped by a validator to a qualifying exit, because its pass
/// can only clear the base; a whole-candidate probe carries a different
/// purpose so its pass is never mistaken for base evidence on the way
/// to a landing.
fn probe_mq_purpose(prefix: usize, len: usize) -> &'static str {
    if prefix == 0 {
        crate::validate::BASE_PROBE_PURPOSE
    } else if prefix == len {
        crate::validate::CANDIDATE_PROBE_PURPOSE
    } else {
        "probe"
    }
}

/// A validation job.
struct Job {
    purpose: &'static str,
    /// The purpose told to the validator as `MQ_PURPOSE` (#1377): finer
    /// than `purpose` for culprit probes (see [`probe_mq_purpose`]); the
    /// same as `purpose` for every other job.
    mq_purpose: &'static str,
    prs: Vec<i64>,
    commit: String,
    /// The commit `prs` were combined onto (the commit itself for `widen`).
    parent: String,
    /// The batch's base commit (`MQ_BASE`): the base it was planned on,
    /// recorded at planning (#1111). Equal to `parent` for a root batch;
    /// for a stacked one, the base its stack stands on.
    base: String,
    /// Where a batch sat in the speculation window when it started; `None` for every other
    /// purpose.
    speculation: Option<Speculation>,
    selection: Selection,
    policy: String,
    /// Tests beyond the complete suite, with [`Selection::All`] (see [`Chosen::extra`]).
    extra: BTreeSet<TestId>,
    /// Every change in the batch is peripheral: the runner gets `$MQ_PERIPHERAL=1` so
    /// its selection can be the focused one.
    peripheral: bool,
    /// The batch was built on the base itself as a disjoint root (see [`Flight::rooted`]);
    /// carried to the donor job so the stale sweeps can keep it under `keep_stale_roots`.
    rooted: bool,
}

/// The handle a red validation left for a rerun of its own failures, with
/// what that validation actually failed. The queue keeps the latest one per
/// commit, because a green, refused or cancelled run has no failures for a
/// runner to rerun and must not replace the red run a probe is confirming.
struct RerunHandle {
    handle: String,
    dir: PathBuf,
    /// The selection the red run was asked for. An unattributed search can
    /// only rerun that exact selection, so it is what such a handle serves.
    selection: Selection,
    failed: BTreeSet<TestId>,
    unattributed: bool,
}

impl RerunHandle {
    fn of(selection: &Selection, ran: &Ran, dir: &Path) -> Option<Self> {
        if !ran.reproduces() {
            return None;
        }
        Some(Self {
            handle: ran.handle.clone()?,
            dir: dir.to_owned(),
            selection: selection.clone(),
            failed: ran.failed(),
            unattributed: ran.results.unattributed,
        })
    }

    /// Whether `job`, at this handle's commit, is a rerun of the failures
    /// the handle names. Only a culprit-search probe ever is: a batch, a
    /// remainder and a widening run each owe the selection they were asked
    /// for, and a runner handed a handle may run only the earlier run's
    /// failures instead. Those jobs do reach an already validated commit:
    /// a change validating speculatively on top of a red batch's singles
    /// rebuilds that batch's tip when the rebuild lands in the same second,
    /// and a widening run revalidates the base itself. A probe asking for a
    /// test this run didn't fail gets no handle either, since that test
    /// isn't in the failures a rerun would run.
    fn serves(&self, job: &Job) -> bool {
        if job.purpose != "probe" {
            return false;
        }
        if self.unattributed {
            return job.selection == self.selection;
        }
        let failed = Selection::of(self.failed.iter().cloned());
        job.selection
            .tests()
            .is_some_and(|tests| !tests.is_empty() && tests.iter().all(|test| failed.covers(test)))
    }
}

/// A batch's place in the speculation window.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Speculation {
    /// 1 for a batch on the base, 2 for one on top of an unvalidated batch, and so on.
    pub depth: usize,
    /// The window (most batches validating at once) when it started.
    pub window: usize,
}

type JobResult = Result<(usize, Ran), String>;

/// One flight a discard dropped, for the no-silent-drop record: its changes,
/// the result it held when the wait for it finished (none when detached or
/// the channel closed), and whether it was a culprit-search probe.
struct DroppedFlight {
    prs: Vec<i64>,
    result: Option<JobResult>,
    probe: bool,
}

/// A would-be root diverted to the stack (#1071): build on `tip` (the
/// `parent_prs` batch) because `likely_prs` is likely to land first for
/// `reason` at predicted pass `p_pass`.
struct LikelyStack {
    tip: String,
    parent_prs: Vec<i64>,
    likely_prs: Vec<i64>,
    reason: &'static str,
    p_pass: f64,
}

/// A batch in the rolling window.
struct Flight {
    id: u64,
    candidate: Candidate,
    chosen: Chosen,
    cancel: Arc<AtomicBool>,
    result: Option<JobResult>,
    /// Later batches are built on this one's candidate. Cleared when it is red while batches
    /// beneath it are still undecided (see [`cut_after`]): it keeps its place, to be decided in
    /// order, but no longer holds a place in the window, and nothing is built on it.
    stacked: bool,
    /// Built on the base itself, disjoint from every batch in flight (a second root):
    /// a red or discarded stack does not cancel it, and it counts in the window.
    rooted: bool,
    /// For a rooted batch, the ids of the batches in flight when it started: every
    /// batch ahead of it in plan order. It is decided as soon as all of them are
    /// decided, and cancelled the moment any of them lands. Empty for other batches.
    jumped_over: BTreeSet<u64>,
    /// Where it sat in the window when it started.
    speculation: Option<Speculation>,
    /// Validations of this candidate that admission refused and that were started again (see
    /// [`Runner::refused_again`]).
    retries: u32,
    /// Whether its retries were counted afresh when it became the head.
    head_round: bool,
    /// The red batch this flight is a culprit-search probe for, by flight id: it validates
    /// like any other flight, but it is never decided as a batch, never built on, and its
    /// result resumes that batch's search instead of deciding anything itself.
    probe_for: Option<u64>,
    /// The culprit search this red batch is waiting on, while its probes are in flight:
    /// the batch keeps its place in the window (cut out of the stack, as a red batch
    /// behind the head is) and is decided when the last probe returns.
    red_work: Option<RedWork>,
    /// The outcome a finished culprit search decided for this batch, waiting for the
    /// decision loop to apply it in order.
    red_outcome: Option<BatchOutcome>,
}

/// One in-flight batch as the intake planner needs to see it to name a
/// planned batch's parent: its changes, candidate tip and parent, and
/// how it was built.
#[derive(Clone, Debug)]
struct FlightView {
    prs: Vec<i64>,
    tip: String,
    parent: String,
    rooted: bool,
    stacked: bool,
    /// Counts toward the window (see `occupied`).
    counts_occupied: bool,
    /// Its validation already came back green (it has not landed yet).
    green: bool,
}

/// The pipeline's window state at one intake point, for naming planned
/// parents (see `Runner::describe_planned_batches`).
#[derive(Clone, Debug)]
struct IntakeView {
    flights: Vec<FlightView>,
    window: usize,
    stack_allowed: bool,
    wide_allowed: bool,
    recent_red_rate: Option<f64>,
}

fn intake_view(
    flights: &VecDeque<Flight>,
    window: usize,
    stack_allowed: bool,
    wide_allowed: bool,
    recent_red_rate: Option<f64>,
) -> IntakeView {
    IntakeView {
        flights: flights
            .iter()
            .map(|flight| FlightView {
                prs: flight.candidate.prs.clone(),
                tip: flight.candidate.tip.clone(),
                parent: flight.candidate.parent.clone(),
                rooted: flight.rooted,
                stacked: flight.stacked,
                counts_occupied: flight.stacked
                    || flight.rooted
                    || flight.probe_for.is_some()
                    || flight.red_work.is_some(),
                green: flight
                    .result
                    .as_ref()
                    .is_some_and(|result| result.as_ref().is_ok_and(|(_, ran)| ran.green())),
            })
            .collect(),
        window,
        stack_allowed,
        wide_allowed,
        recent_red_rate,
    }
}

/// Observations of one prefix during a culprit search.
#[derive(Clone, Debug, Default)]
struct Obs {
    fails: usize,
    passes: usize,
    /// Probes that observed nothing conclusive (`Missing`/`Skip`-only):
    /// counted separately so they never read as a pass.
    unknowns: usize,
    failed: BTreeSet<TestId>,
    /// Why one sighting of a failure here confirms it, if it does: a deterministic check (the
    /// validator's `RERUN-EXEMPT:` marker), or same-commit confirmation being off.
    once: Option<&'static str>,
}

/// [`Obs::once`] for a deterministic check.
const DETERMINISTIC_ONCE: &str =
    "seen once: a deterministic check, which a rerun of the same tree cannot change";

/// [`Obs::once`] when same-commit confirmation is off.
const UNCONFIRMED_ONCE: &str =
    "seen once: same-commit confirmation is off (validator.confirm_reruns)";

#[derive(Clone, Copy, Eq, PartialEq)]
enum Seen {
    Unknown,
    Pass,
    Fail,
}

impl Obs {
    fn seen(&self) -> Seen {
        if self.passes > 0 {
            Seen::Pass
        } else if self.fails > 0 {
            Seen::Fail
        } else {
            Seen::Unknown
        }
    }

    fn confirmed_fail(&self) -> bool {
        self.passes == 0 && (self.fails >= 2 || (self.fails == 1 && self.once.is_some()))
    }

    /// How a confirmed failure was confirmed, for the reason that names it.
    fn confirmation(&self) -> &'static str {
        match self.once {
            Some(once) if self.fails < 2 => once,
            _ => "seen twice",
        }
    }
}

/// The verdict a hold for a ruling waits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Hold {
    /// Tests passed only after a retry.
    GreenFlaky,
    /// The host refused every measurement of tests on a run and on its rerun.
    InfraBlocked,
}

impl Hold {
    fn label(self) -> &'static str {
        match self {
            Hold::GreenFlaky => crate::validate::FLAKY_MARKER,
            Hold::InfraBlocked => crate::validate::INFRA_BLOCKED_MARKER,
        }
    }
}

/// [`RulingRecord::ruling`](crate::decisions::RulingRecord) of a ruling given with
/// `merge-queue accept-flaky`.
const ACCEPT_FLAKY: &str = "accept-flaky";

/// [`RulingRecord::ruling`](crate::decisions::RulingRecord) of the known-flaky list's standing
/// ruling.
const KNOWN_FLAKY: &str = "known-flaky";

/// A ruling on a batch that passed only after retries: the batch's validated candidate, who
/// ruled and why, and the tests retried.
struct Accepted {
    held: HeldCandidate,
    ruling: Ruling,
    flaky: Vec<String>,
}

enum Culprit {
    /// The bare parent fails the focus (seen twice, or once for a deterministic check), with
    /// how that was confirmed.
    BaseRed(BTreeSet<TestId>, &'static str),
    /// The full candidate passed the focus on rerun.
    Flaky(BTreeSet<TestId>),
    /// The validator holds the full candidate's rerun for a ruling: it passed only because of
    /// the rerun (GREEN_FLAKY), or the host refused to measure these tests on both runs
    /// (INFRA-BLOCKED). Neither lands nor ejects.
    Held(Hold, Vec<TestId>),
    /// A probe was refused by admission: no culprit can be named; defer the batch.
    Refused(String),
    /// A probe observed nothing conclusive (`Missing`/`Skip`-only): no
    /// culprit can be named; the batch stays queued rather than guessing,
    /// and the run goes on without it (#1379).
    Inconclusive(String),
    /// A probe's donor job was cancelled as stale (the base moved under
    /// the search): the search is abandoned and the batch recomposed on
    /// the current base, like any stale batch.
    Stale,
    /// The change at `index` makes the focus fail (seen twice, or once for a deterministic
    /// check) and the prefix before it passes.
    Found {
        index: usize,
        failed: BTreeSet<TestId>,
        flaky: BTreeSet<TestId>,
        /// How the failure was confirmed ([`Obs::confirmation`]).
        confirmation: &'static str,
    },
}

/// A culprit search in progress: the observations so far, from which the next probes (or
/// the verdict) are derived. Kept apart from the validations themselves, so a search can
/// pause while its probes run as ordinary window flights and resume when they return,
/// instead of joining them on the spot.
/// Evidence that a culprit search's focus passes on the base itself
/// (#1187 mq-singleton-eject).
#[derive(Clone, Copy, Default)]
struct BaseEvidence {
    /// The base is a validated queue landing.
    queue_landing: bool,
    /// A recorded green at the base tree covers the focus.
    recorded_green: bool,
}

struct CulpritSearch {
    candidate: Candidate,
    focus: Selection,
    obs: BTreeMap<usize, Obs>,
    /// Prefixes the probes in flight are measuring, aligned with their jobs.
    probes: Vec<usize>,
    /// The prefix-0 pass came from `trust_base`, not from a measurement.
    base_synthetic: bool,
    /// The base (prefix 0) is a validated queue landing.
    base_queue_landing: bool,
    /// The prefix-0 probe passed every selected test but exited with this
    /// status (its receipt did not qualify), counted as base-pass evidence
    /// for a deterministic singleton (#1379 mq-unknown-probe-singleton).
    base_probe_unqualified: Option<i32>,
}

impl CulpritSearch {
    fn new(
        candidate: &Candidate,
        focus: &Selection,
        first_failed: &BTreeSet<TestId>,
        first_deterministic: bool,
        trust_base: bool,
        confirm_reruns: bool,
        base: BaseEvidence,
    ) -> Self {
        // Off, one sighting of any failure confirms it.
        let unconfirmed = (!confirm_reruns).then_some(UNCONFIRMED_ONCE);
        let mut obs: BTreeMap<usize, Obs> = BTreeMap::new();
        obs.insert(
            candidate.prs.len(),
            Obs {
                fails: 1,
                passes: 0,
                unknowns: 0,
                failed: first_failed.clone(),
                once: if first_deterministic {
                    Some(DETERMINISTIC_ONCE)
                } else {
                    unconfirmed
                },
            },
        );
        // Evidence the focus passes on the base itself. A recorded green at
        // the base tree is measured evidence; a `trust_base` pass is only an
        // assumption, and only for a base this queue landed after validating
        // it. On any other base (a direct push) the synthetic pass counts as
        // no evidence: prefix 0 stays unknown and is probed before a
        // singleton at index 0 can be blamed.
        let mut base_synthetic = false;
        if !candidate.prs.is_empty() && base.recorded_green {
            obs.insert(
                0,
                Obs {
                    passes: 1,
                    ..Obs::default()
                },
            );
        } else if trust_base && base.queue_landing && !candidate.prs.is_empty() {
            obs.insert(
                0,
                Obs {
                    passes: 1,
                    ..Obs::default()
                },
            );
            base_synthetic = true;
        }
        Self {
            candidate: candidate.clone(),
            focus: focus.clone(),
            obs,
            probes: Vec::new(),
            base_synthetic,
            base_queue_landing: base.queue_landing,
            base_probe_unqualified: None,
        }
    }

    /// Whether the batch's own red was deterministic (confirmed on the
    /// validator's deterministic marker, so one sighting confirms it).
    fn batch_deterministic(&self) -> bool {
        self.obs
            .get(&self.candidate.prs.len())
            .is_some_and(|obs| obs.once == Some(DETERMINISTIC_ONCE))
    }

    fn seen(&self, i: usize) -> Seen {
        self.obs.get(&i).map_or(Seen::Unknown, Obs::seen)
    }

    fn confirmed(&self, i: usize) -> bool {
        self.obs.get(&i).is_some_and(Obs::confirmed_fail)
    }

    /// The verdict the observations already decide, if any.
    fn verdict(&self) -> Option<Culprit> {
        let n = self.candidate.prs.len();
        let flaky: BTreeSet<TestId> = self
            .obs
            .values()
            .filter(|o| o.passes > 0 && o.fails > 0)
            .flat_map(|o| o.failed.iter().cloned())
            .collect();
        if self.seen(n) == Seen::Pass {
            return Some(Culprit::Flaky(flaky));
        }
        if self.confirmed(0) {
            return Some(Culprit::BaseRed(
                self.obs[&0].failed.clone(),
                self.obs[&0].confirmation(),
            ));
        }
        let hi = (0..=n).find(|i| self.seen(*i) == Seen::Fail).unwrap_or(n);
        let lo = (0..hi).rev().find(|i| self.seen(*i) == Seen::Pass);
        if hi > 0 && lo == Some(hi - 1) && self.confirmed(hi) {
            return Some(Culprit::Found {
                index: hi - 1,
                failed: self.obs[&hi].failed.clone(),
                flaky,
                confirmation: self.obs[&hi].confirmation(),
            });
        }
        None
    }

    /// The prefixes to probe next, when no verdict is decided yet.
    fn probe_points(&self, width: usize) -> Vec<usize> {
        let n = self.candidate.prs.len();
        let hi = (0..=n).find(|i| self.seen(*i) == Seen::Fail).unwrap_or(n);
        let lo = (0..hi).rev().find(|i| self.seen(*i) == Seen::Pass);
        let mut probes: Vec<usize> = Vec::new();
        if hi == 0 {
            probes.push(0);
        } else {
            if lo.is_none() {
                probes.push(0);
            }
            let start = lo.unwrap_or(0);
            let room = width.saturating_sub(probes.len());
            for k in 1..=room {
                let point = start + (hi - start) * k / (room + 1);
                if point > start && point < hi && !probes.contains(&point) {
                    probes.push(point);
                }
            }
            if probes.len() < width && !self.confirmed(hi) {
                probes.push(hi);
            }
            if probes.is_empty() {
                probes.push(hi);
            }
        }
        probes
    }

    /// Record one round of probe results. `Some` verdict ends the search at once (a
    /// refusal, a hold, an inconclusive probe); `None` means probe again or read the
    /// verdict from the observations.
    fn record(
        &mut self,
        probes: &[usize],
        results: Vec<JobResult>,
        confirm_reruns: bool,
    ) -> Result<Option<Culprit>, String> {
        let n = self.candidate.prs.len();
        let unconfirmed = (!confirm_reruns).then_some(UNCONFIRMED_ONCE);
        for (i, result) in probes.iter().zip(results) {
            let (_, ran) = result?;
            // A probe cancelled as stale observed nothing about the
            // candidate: the base moved under the search, so the search
            // is abandoned and the batch recomposed, never counted as
            // an inconclusive observation.
            if ran.cancelled
                && ran
                    .cannot_execute
                    .as_deref()
                    .is_some_and(|detail| detail.contains("stale:"))
            {
                return Ok(Some(Culprit::Stale));
            }
            if ran.refused() {
                return Ok(Some(Culprit::Refused(refusal_detail(&ran))));
            }
            // A rerun of the whole candidate the validator holds for a ruling: no verdict on
            // the change either way. Only a validator that prints the markers gets here.
            if *i == n && !ran.cancelled {
                if !ran.infra_blocked.is_empty() {
                    return Ok(Some(Culprit::Held(
                        Hold::InfraBlocked,
                        ran.infra_blocked.clone(),
                    )));
                }
                if ran.green() && !ran.flaky_passes.is_empty() {
                    return Ok(Some(Culprit::Held(
                        Hold::GreenFlaky,
                        ran.flaky_passes.clone(),
                    )));
                }
            }
            if !ran.infra_blocked.is_empty() {
                return Ok(Some(Culprit::Inconclusive(format!(
                    "probe at prefix {i} of {} was INFRA-BLOCKED ({}): the host refused to measure it",
                    self.candidate.prs.len(),
                    ids(&ran.infra_blocked.clone())
                ))));
            }
            let deterministic_singleton = *i == 0 && n == 1 && self.batch_deterministic();
            let entry = self.obs.entry(*i).or_default();
            match ran.probe_observation() {
                ProbeObservation::Fail => {
                    entry.fails += 1;
                    entry.failed.extend(ran.reproduced());
                    if ran.deterministic_red() {
                        entry.once = Some(DETERMINISTIC_ONCE);
                    } else if entry.once.is_none() {
                        entry.once = unconfirmed;
                    }
                }
                ProbeObservation::Pass => entry.passes += 1,
                ProbeObservation::Unknown => {
                    // A deterministic singleton whose base probe passed
                    // every selected test but exited unqualified observed
                    // the base passing: blame the singleton (#1379). Any
                    // other inconclusive probe stays inconclusive.
                    if deterministic_singleton {
                        if let Some(exit) = ran.all_passed_unqualified_exit() {
                            entry.passes += 1;
                            self.base_probe_unqualified = Some(exit);
                            continue;
                        }
                    }
                    entry.unknowns += 1;
                    return Ok(Some(Culprit::Inconclusive(if ran.is_empty_red() {
                        format!(
                            "probe at prefix {i} of {} was a {} (exit {}): it can name no culprit",
                            self.candidate.prs.len(),
                            crate::validate::NO_RECORDED_RESULT,
                            ran.exit.map_or("none".to_owned(), |code| code.to_string())
                        )
                    } else if let Some(exit) = ran.all_passed_unqualified_exit() {
                        // #1380 mq-probe-pass-stop-text: the probe did
                        // observe passes; its receipt just did not
                        // qualify, which counts as no evidence.
                        format!(
                            "probe at prefix {i} of {} passed every selected test but exited {exit} (the validator's receipt did not qualify), which counts as no evidence",
                            self.candidate.prs.len()
                        )
                    } else {
                        format!(
                            "probe at prefix {i} of {} observed only missing/skipped tests (no pass, no reproduced failure)",
                            self.candidate.prs.len()
                        )
                    })));
                }
            }
        }
        Ok(None)
    }
}

/// A red batch's culprit search and everything its decision needs, held on its flight
/// while its probes are out (see [`Flight::red_work`]).
struct RedWork {
    chosen: Chosen,
    seen_failed: BTreeSet<TestId>,
    unproven: BTreeSet<TestId>,
    validations: Vec<usize>,
    flaky: BTreeSet<TestId>,
    carried: bool,
    attributed: bool,
    deterministic: bool,
    search: CulpritSearch,
    /// Another disjoint batch failed the same test on the same base: the
    /// base is suspect, so a singleton verdict holds instead of ejecting.
    base_suspect: bool,
}

/// One red batch's failure on its base, for base-suspect detection.
#[derive(Clone, Debug)]
struct BaseSighting {
    parent: String,
    prs: Vec<i64>,
    failed: BTreeSet<TestId>,
}

/// Failures shared with a disjoint batch on the same base (no change in
/// common): the base-suspect signal. A batch never matches itself, and a
/// different base never matches.
fn disjoint_shared_failure(
    sightings: &[BaseSighting],
    parent: &str,
    prs: &[i64],
    failed: &BTreeSet<TestId>,
) -> BTreeSet<TestId> {
    sightings
        .iter()
        .filter(|s| s.parent == parent && s.prs.iter().all(|pr| !prs.contains(pr)))
        .flat_map(|s| s.failed.intersection(failed).cloned().collect::<Vec<_>>())
        .collect()
}

/// What advancing a red batch's search does next.
enum RedStep {
    /// Probes to start as window flights: the batch waits on them.
    Probing(Vec<Job>),
    /// The batch is decided.
    Decided(BatchOutcome),
}

/// What beginning a red batch's decision does next.
enum RedStart {
    /// The search work, to advance.
    Work(Box<RedWork>),
    /// Decided without a search.
    Decided(BatchOutcome),
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Closes landed pull requests beside the run loop. A close goes through the hosting request
/// budget, which every client of the account on the host shares, and waits up to the network
/// limit for it: closed in the loop, the four changes of one landing held every batch for up to
/// 20 minutes while other clients had spent the budget. A landing marks its changes
/// `close_pending` and wakes the closer, which closes them with no lock held
/// ([`crate::sync::close_postponed`], which decides done from one batched
/// state read, caps closes per pass, and backs off a close that keeps
/// failing); the run records the closes at its batch
/// boundaries ([`crate::sync::record_closed`]). One closer per process, so two runs in one
/// process never close a change twice.
#[derive(Default)]
struct Closer {
    /// A landing asked for closes since the closer last looked.
    wanted: bool,
    /// Whether the closer thread is running.
    running: bool,
    /// The closer thread, for a run that waits for its closes.
    thread: Option<std::thread::JoinHandle<()>>,
}

fn closer() -> &'static Mutex<Closer> {
    static CLOSER: std::sync::OnceLock<Mutex<Closer>> = std::sync::OnceLock::new();
    CLOSER.get_or_init(Mutex::default)
}

/// Wake the closer from outside a run (the serve loop, so `close_pending`
/// changes drain even with no label sync and no landing in progress).
pub fn wake_closer(state: &State, config: &Config) {
    close_beside(state, config);
}

/// Wake the closer, starting it when it is not running. A wake while it runs makes it look
/// again once it is done, so a change marked during a pass is not left behind.
fn close_beside(state: &State, config: &Config) {
    let mut guard = lock(closer());
    guard.wanted = true;
    if guard.running {
        return;
    }
    guard.running = true;
    let (state, config) = (state.clone(), config.clone());
    guard.thread = Some(std::thread::spawn(move || loop {
        {
            let mut guard = lock(closer());
            if !guard.wanted {
                guard.running = false;
                return;
            }
            guard.wanted = false;
        }
        if let Err(error) = crate::sync::close_postponed(&state, &config) {
            eprintln!("merge-queue: landed pull requests not closed yet: {error}");
        }
    }));
}

/// Wait until the closer has done what it was asked.
fn wait_for_closes() {
    let thread = lock(closer()).thread.take();
    if let Some(thread) = thread {
        let _ = thread.join();
    }
}

/// Backoff before refusal retry `attempt` (0-based): base doubled per attempt, capped at 60s.
/// A base of 0 means no delay.
pub fn refusal_backoff(attempt: u32, base_secs: u64) -> Duration {
    if base_secs == 0 {
        return Duration::ZERO;
    }
    let factor = 1u64.checked_shl(attempt.min(6)).unwrap_or(64);
    Duration::from_secs((base_secs.saturating_mul(factor)).min(60))
}

/// RFC 3339 time `delay` from now, for a deferred change's `next_retry_at`.
fn retry_after_time(delay: Duration) -> String {
    let at = chrono::Utc::now() + chrono::Duration::from_std(delay).unwrap_or_default();
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Human detail for a refused validation: for a validator that could not execute, what
/// happened, the command and the `PATH` it ran with.
fn refusal_detail(ran: &Ran) -> String {
    if let Some(why) = &ran.cannot_execute {
        return why.clone();
    }
    // An empty-red refusal (see `validator.empty_red`) keeps the unattributed flag
    // on its cleared results: name what actually happened, not a COULD_NOT_RUN exit.
    if ran.refused && ran.results.unattributed && ran.exit != Some(crate::validate::REFUSAL_EXIT) {
        return match ran.exit {
            Some(code) => format!("{} (exit {code})", crate::validate::NO_RECORDED_RESULT),
            None => crate::validate::NO_RECORDED_RESULT.to_owned(),
        };
    }
    match ran.exit {
        Some(code) => format!("exit {code} ({})", crate::validate::REFUSAL_MARKER),
        None => format!("no exit status ({})", crate::validate::REFUSAL_MARKER),
    }
}

/// Failed tests as a label for a reason: the IDs, or the empty-red name when there
/// are none, so a reason never reads as a failed-test list with nothing in it.
fn failed_label(tests: &[TestId]) -> String {
    if tests.is_empty() {
        crate::validate::NO_RECORDED_RESULT.to_owned()
    } else {
        ids(tests)
    }
}

/// A queue run in progress. All state is behind locks, so validation threads and the landing
/// loop share one runner.
pub struct Runner<'a> {
    state: &'a State,
    config: Config,
    git: Git,
    validator: Box<dyn Validator>,
    options: RunOptions,
    width: usize,
    max_window: usize,
    run_dir: PathBuf,
    slots: Slots,
    items: Mutex<BTreeMap<i64, Item>>,
    deps: Mutex<BTreeMap<i64, BTreeSet<i64>>>,
    /// Changes ejected or set aside in this run; never rebuilt into a candidate again.
    excluded: Mutex<BTreeSet<i64>>,
    /// Changes already taken back in at the same head they were excluded at in this run
    /// (#1050): once per run, so a change that keeps failing is not revalidated in a loop.
    resubmitted_same_head: Mutex<BTreeSet<i64>>,
    /// Whether the one extra intake round past the intake window has been
    /// spent in this run (#1087; see [`Self::late_intake_round`]).
    late_intake_taken: Mutex<bool>,
    /// Flights this run dropped without consuming their results, by id
    /// with why each was dropped (#1103): a late result for one is
    /// discarded with its reason instead of logged as unknown. Only
    /// [`Self::drop_withdrawn_flights`] drops flights that way; the
    /// discard paths drain their results before returning.
    dropped_flights: Mutex<BTreeMap<u64, String>>,
    /// The validator donor jobs published now carry: the run's starting validator, replaced
    /// at plan-intake when the config on disk changes (#1050).
    publish_validator: Mutex<crate::state::ValidatorConfig>,
    /// Heads of changes landed (or simulated as landed) in this run.
    landed_heads: Mutex<Vec<String>>,
    /// Changes whose rebased copies a candidate built in this run carries, by the candidate's
    /// commit and each of its prefixes, the batches beneath it in the window included. A batch
    /// built on one of these commits treats those changes as landed.
    carried: Mutex<BTreeMap<String, Vec<i64>>>,
    /// Changes this run split off a red batch (see [`Self::split_red`] and
    /// [`Self::red_without_probe`]): every later plan in the run gives each a batch of its own,
    /// so taking in a request does not batch them together again.
    solo: Mutex<BTreeSet<i64>>,
    /// Simulated base for shadow and dry runs.
    simulated: Mutex<Option<String>>,
    base: Mutex<String>,
    next_validation: Mutex<usize>,
    started: Instant,
    report: Mutex<RunReport>,
    events: Mutex<std::fs::File>,
    /// Latest red run's handle per validated commit, for same-commit reruns
    /// (`MQ_RERUN_FROM`, `MQ_RERUN_OF`; see [`RerunHandle`]).
    handles: Mutex<BTreeMap<String, RerunHandle>>,
    /// Budgeted hosting client, when landed pull requests are to be closed.
    hosting: Option<crate::github::Hosting>,
    /// Donor validators, when `validator.offload` is not off.
    donors: Option<Donors>,
    /// The writer lock the caller holds, when the run may apply recorded requests itself.
    writer: Option<&'a Lock>,
    /// Whether the `stopped` event has been logged for this run (at the stop
    /// decision, not at the run's end).
    stopped_logged: Mutex<bool>,
    /// Set at a stop decision: no donor job is re-leased after it.
    stopping: AtomicBool,
    /// Candidates that were green on a previous base in this run and went
    /// stale only because other changes landed (see `stale-green-stacked`).
    stale_greens: Mutex<BTreeMap<i64, StaleGreen>>,
    /// Current serve order for donor claim indices (#1196 front-starve):
    /// flight batches in window order, then pending batches.
    claim_order: Mutex<Vec<Vec<i64>>>,
    /// Plan generation stamped on donor jobs; bumped whenever the serve
    /// order changes, so indices from a superseded plan stop counting.
    plan_generation: Mutex<u64>,
    /// Red batches seen on each base in this run, for base-suspect holds.
    base_sightings: Mutex<Vec<BaseSighting>>,
}

/// A green that went stale in this run: where it was green, and what had
/// already landed when that was recorded.
#[derive(Clone, Debug)]
struct StaleGreen {
    /// Base the green candidate was built on.
    green_base: String,
    /// The green candidate itself.
    green_tip: String,
    /// Changes landed when the stale green was recorded.
    landed_before: BTreeSet<i64>,
}

impl<'a> Runner<'a> {
    /// Prepare a run: load config, items and validator, and allocate the run directory.
    pub fn new(state: &'a State, options: RunOptions) -> Result<Self, String> {
        let config = state.config()?;
        let publish_validator = config.validator.clone();
        let validator = from_config(&config.validator)?;
        let offload = crate::state::Offload::parse(
            options
                .offload
                .as_deref()
                .unwrap_or(config.validator.offload.as_str()),
        )?;
        let donors = if offload == crate::state::Offload::Off || options.dry_run {
            None
        } else {
            let mut store = crate::donor::Store::new(&state.root);
            store.lease_secs = config.donors.lease();
            store.could_not_run_limit = config.donors.could_not_run_limit();
            store.host_fault_escalate_after = config.donors.host_fault_escalate_after();
            store.stale_donor_secs = config.donors.stale_donor_secs();
            if offload == crate::state::Offload::Decide {
                store.compare_only = config.donors.compare_only.iter().cloned().collect();
            }
            match crate::donor::tool_identity(&config.validator, &config.repo) {
                Ok(tool) => {
                    let reason = "superseded: the run that published it ended without settling it";
                    let swept = if offload == crate::state::Offload::Compare {
                        store.cancel_all_live_but_landed(reason)
                    } else {
                        store.cancel_all_live(reason)
                    };
                    match swept {
                        Ok(swept) if !swept.is_empty() => eprintln!(
                            "merge-queue: cancelled {} donor job(s) an earlier run left live",
                            swept.len()
                        ),
                        Ok(_) => {}
                        Err(error) => {
                            eprintln!("merge-queue: cannot sweep earlier donor jobs: {error}")
                        }
                    }
                    Some(Donors {
                        store,
                        mode: offload,
                        tool: Mutex::new(tool),
                        published: Mutex::new(Vec::new()),
                    })
                }
                // Compare mode never lets the donor side affect local validation.
                Err(error) if offload == crate::state::Offload::Compare => {
                    eprintln!("merge-queue: donors off for this run: {error}");
                    None
                }
                Err(error) => return Err(format!("offload decide: {error}")),
            }
        };
        let simulate = options.shadow || options.dry_run;
        if !simulate && !matches!(config.land.driver.as_str(), "push" | "command") {
            return Err(format!(
                "land.driver is {:?}; set it to `push` or `command`, or run with --shadow",
                config.land.driver
            ));
        }
        let width = options.depth.unwrap_or(config.depth).max(1);
        let configured_max = options.max_depth.unwrap_or(config.max_depth);
        let max_window = if configured_max == 0 {
            width
        } else {
            configured_max.max(width)
        };
        let git = repo(state, &config)?;
        let config_close_prs = config.land.close_prs && !simulate;
        let config_github = config.github.clone();
        let config_net_timeout = config.net_timeout();
        let (run_id, run_dir) = state.new_run()?;
        let events = std::fs::File::create(run_dir.join("events.jsonl"))
            .map_err(|error| format!("cannot create events log: {error}"))?;
        let items: BTreeMap<i64, Item> = state
            .items()?
            .into_iter()
            .map(|item| (item.pr, item))
            .collect();
        // Changes escalated to their owner are held: never built into a candidate until
        // `merge-queue retry`. A shadow run reads its own ledger, since it writes no items.
        let mut held: BTreeSet<i64> = items
            .values()
            .filter(|item| item.status == ItemStatus::Queued && !item.escalated.is_empty())
            .map(|item| item.pr)
            .collect();
        if simulate {
            for (pr, entry) in state.shadow_refusals()? {
                if !entry.escalated.is_empty()
                    && items.get(&pr).is_some_and(|item| item.head == entry.head)
                {
                    held.insert(pr);
                }
            }
        }
        let initial_plan_generation = donors
            .as_ref()
            .map(|donors| donors.store.current_plan_generation())
            .unwrap_or(0);
        // One slot per concurrent validation, plus one for selection queries.
        let slots = Slots::new(
            git.clone(),
            state.scratch_dir(),
            max_window + 1,
            config.validator.clean_ignored,
        );
        let mode = if options.dry_run {
            "dry-run"
        } else if options.shadow {
            "shadow"
        } else {
            "run"
        };
        Ok(Self {
            state,
            config,
            git,
            validator,
            width,
            max_window,
            run_dir,
            slots,
            items: Mutex::new(items),
            deps: Mutex::new(BTreeMap::new()),
            excluded: Mutex::new(held),
            resubmitted_same_head: Mutex::new(BTreeSet::new()),
            late_intake_taken: Mutex::new(false),
            dropped_flights: Mutex::new(BTreeMap::new()),
            publish_validator: Mutex::new(publish_validator),
            landed_heads: Mutex::new(Vec::new()),
            carried: Mutex::new(BTreeMap::new()),
            solo: Mutex::new(BTreeSet::new()),
            simulated: Mutex::new(None),
            base: Mutex::new(String::new()),
            next_validation: Mutex::new(0),
            started: Instant::now(),
            report: Mutex::new(RunReport {
                run: run_id,
                mode: mode.to_owned(),
                ..RunReport::default()
            }),
            events: Mutex::new(events),
            handles: Mutex::new(BTreeMap::new()),
            hosting: if config_close_prs {
                Some(crate::github::Hosting::new(
                    &config_github,
                    &state.root,
                    config_net_timeout,
                )?)
            } else {
                None
            },
            donors,
            options,
            writer: None,
            stopped_logged: Mutex::new(false),
            stopping: AtomicBool::new(false),
            stale_greens: Mutex::new(BTreeMap::new()),
            claim_order: Mutex::new(Vec::new()),
            plan_generation: Mutex::new(initial_plan_generation),
            base_sightings: Mutex::new(Vec::new()),
        })
    }

    /// Let the run apply requests recorded while it holds the queue under `writer`, the
    /// writer lock its caller holds (see [`RunOptions::intake_poll`]).
    pub fn holding(mut self, writer: &'a Lock) -> Self {
        self.writer = Some(writer);
        self
    }

    fn simulating(&self) -> bool {
        self.options.shadow || self.options.dry_run
    }

    /// Publish the batches being validated or decided now (see [`RunOptions::window`]).
    fn publish_window(&self, batches: Vec<Vec<i64>>) {
        if let Some(window) = &self.options.window {
            *lock(window) = batches;
        }
    }

    /// Whether the daemon running this run has been asked to drain (see [`crate::drain`]).
    fn draining(&self) -> bool {
        self.options
            .drain_pid
            .is_some_and(|pid| crate::drain::requested_for(self.state, pid).is_some())
    }

    fn event(&self, kind: &str, detail: &str) {
        let line = serde_json::json!({"at": now(), "kind": kind, "detail": detail});
        {
            use std::io::Write;
            let _ = writeln!(lock(&self.events), "{line}");
        }
        if !self.options.quiet {
            eprintln!("merge-queue: {kind}: {detail}");
        }
    }

    /// Log the run's stop at the decision, at once: the `stopped` event is
    /// written before any in-flight work is waited on, the serve heartbeat's
    /// shared stopping line is set, and no donor job is re-leased after it.
    /// Logged once per run; the run's end does not repeat it.
    fn log_stopped(&self, reason: &str, waiting: &[Vec<i64>]) {
        self.stopping.store(true, Ordering::Relaxed);
        let detail = if waiting.is_empty() {
            reason.to_owned()
        } else {
            let flights: Vec<String> = waiting.iter().map(|prs| list(prs)).collect();
            format!("{reason}; waiting for {} to return", flights.join(", "))
        };
        if let Some(shared) = &self.options.stopping {
            *lock(shared) = format!("stopping: {detail}");
        }
        let mut logged = lock(&self.stopped_logged);
        if !*logged {
            *logged = true;
            drop(logged);
            self.event("stopped", &detail);
        }
    }

    /// Record `candidate` as green on its parent base, for a later
    /// stale-green stacking decision in this run.
    fn record_stale_green(&self, candidate: &Candidate) {
        let landed_before: BTreeSet<i64> = lock(&self.report)
            .landed
            .iter()
            .flat_map(|landed| landed.prs.iter().copied())
            .collect();
        let mut greens = lock(&self.stale_greens);
        for pr in &candidate.prs {
            greens.insert(
                *pr,
                StaleGreen {
                    green_base: candidate.parent.clone(),
                    green_tip: candidate.tip.clone(),
                    landed_before: landed_before.clone(),
                },
            );
        }
    }

    /// Whether `prs` may stack on `stack_tip` despite the stack gate: every
    /// change was green on the immediately previous base in this run, its
    /// files share no hand-written path with what landed since, and merging
    /// its green candidate onto the stack head conflicts in generated paths
    /// at most. Returns the previous green base and the landed changes it was
    /// checked against.
    fn stale_green_stack(&self, prs: &[i64], stack_tip: &str) -> Option<(String, Vec<i64>)> {
        let greens = lock(&self.stale_greens).clone();
        let first = greens.get(prs.first()?)?;
        if prs.iter().any(|pr| {
            greens
                .get(pr)
                .is_none_or(|g| g.green_base != first.green_base || g.green_tip != first.green_tip)
        }) {
            return None;
        }
        let current_base = lock(&self.base).clone();
        if first.green_base == current_base {
            return None;
        }
        let landed_now: BTreeSet<i64> = lock(&self.report)
            .landed
            .iter()
            .flat_map(|landed| landed.prs.iter().copied())
            .collect();
        let landed_since: Vec<i64> = landed_now
            .difference(&first.landed_before)
            .copied()
            .collect();
        // Generated paths (`regenerate.paths`) are not overlap: the combination settles their
        // conflicts on the target's side and the regenerate command rewrites them on every
        // candidate, so sharing one says nothing about whether the green still holds.
        let regenerate = &self.config.regenerate;
        let hand_written = |paths: BTreeSet<String>| -> BTreeSet<String> {
            paths
                .into_iter()
                .filter(|path| !regenerate.covers(path))
                .collect()
        };
        let candidate_files = hand_written(
            self.git
                .changed_files(&first.green_base, &first.green_tip)
                .ok()?,
        );
        let landed_files = hand_written(
            self.git
                .changed_files(&first.green_base, &current_base)
                .ok()?,
        );
        if !candidate_files.is_disjoint(&landed_files) {
            return None;
        }
        if !self
            .git
            .merge_conflicts(stack_tip, &first.green_tip)
            .is_ok_and(|paths| paths.iter().all(|path| regenerate.covers(path)))
        {
            return None;
        }
        Some((first.green_base.clone(), landed_since))
    }

    /// Forget stale-green records for `prs` (their candidate is being built,
    /// stacked or not, so the previous green is spent).
    fn clear_stale_greens(&self, prs: &[i64]) {
        let mut greens = lock(&self.stale_greens);
        for pr in prs {
            greens.remove(pr);
        }
    }

    /// The real base (fetched), or the simulated one in shadow and dry runs.
    fn current_base(&self) -> Result<String, String> {
        if self.simulating() {
            if let Some(simulated) = lock(&self.simulated).clone() {
                return Ok(simulated);
            }
        }
        let (base, _) = ops::refresh(&self.git, &self.config, &[])?;
        Ok(base)
    }

    /// Record a refusal deferral for `prs`: each change stays `queued`, its refusal count
    /// grows, and `next_retry_at` is set from the backoff for that count. A change whose count
    /// reaches `validator.max_deferrals` is escalated to its owner instead: held, with an
    /// alarm, until `merge-queue retry`. Shadow runs, which write no items, count in the
    /// shadow ledger so the bound holds there too. Returns the retry-after time and the new
    /// refusal count (from the first change).
    fn defer_refusal(&self, prs: &[i64], detail: &str) -> Result<(String, u32), String> {
        let base = self.config.validator.refusal_backoff();
        let limit = self.config.validator.deferral_limit();
        let escalation = |count: u32| {
            format!("validation did not run {count} time(s) (the bound is {limit}); last: {detail}")
        };
        let mut retry_after = String::new();
        let mut refusals = 0u32;
        let mut escalated = Vec::new();
        if !self.simulating() {
            let mut items = lock(&self.items);
            for pr in prs {
                if let Some(item) = items.get_mut(pr) {
                    item.validation_refusals = item.validation_refusals.saturating_add(1);
                    refusals = item.validation_refusals;
                    item.last_refusal = detail.to_owned();
                    item.deciding_report = self.run_dir.join("report.md").display().to_string();
                    item.deciding_failed.clear();
                    if item.validation_refusals >= limit {
                        item.escalated = escalation(item.validation_refusals);
                        item.next_retry_at.clear();
                        let note = item.escalated.clone();
                        item.log("escalated", note.clone());
                        self.fire_hook("on_escalated", &[*pr], serde_json::json!({"reason": note}));
                        escalated.push(*pr);
                    } else {
                        let delay =
                            refusal_backoff(item.validation_refusals.saturating_sub(1), base);
                        retry_after = retry_after_time(delay);
                        item.next_retry_at = retry_after.clone();
                        item.log(
                            "validation-refused",
                            format!(
                                "{detail}; stays queued, retry after {} (refusal {} of {limit})",
                                item.next_retry_at, item.validation_refusals
                            ),
                        );
                    }
                    self.state.save_item(item)?;
                }
            }
        } else {
            let items = lock(&self.items);
            let mut ledger = self.state.shadow_refusals()?;
            for pr in prs {
                let head = items
                    .get(pr)
                    .map(|item| item.head.clone())
                    .unwrap_or_default();
                let entry = ledger.entry(*pr).or_default();
                if entry.head != head {
                    *entry = crate::state::ShadowRefusal {
                        head,
                        ..Default::default()
                    };
                }
                entry.refusals = entry.refusals.saturating_add(1);
                refusals = entry.refusals;
                if entry.refusals >= limit {
                    entry.escalated = escalation(entry.refusals);
                    self.fire_hook(
                        "on_escalated",
                        &[*pr],
                        serde_json::json!({"reason": entry.escalated.clone()}),
                    );
                    escalated.push(*pr);
                }
            }
            self.state.save_shadow_refusals(&ledger)?;
        }
        if retry_after.is_empty() {
            retry_after = retry_after_time(refusal_backoff(refusals.saturating_sub(1), base));
            refusals = refusals.max(1);
        }
        lock(&self.report).deferred.push(Deferred {
            prs: prs.to_vec(),
            reason: detail.to_owned(),
            retry_after: retry_after.clone(),
            refusals,
            escalated: escalated.clone(),
        });
        self.event(
            "validation-refused",
            &format!(
                "{}: {detail}; stays queued, retry after {retry_after}",
                list(prs)
            ),
        );
        if !escalated.is_empty() {
            let alarm = format!(
                "ALARM: {} escalated to the owner: {}; held until `merge-queue retry {}`",
                list(&escalated),
                escalation(refusals),
                escalated
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            eprintln!("merge-queue: {alarm}");
            self.event("escalated", &alarm);
        }
        Ok((retry_after, refusals))
    }

    /// Hold a batch for a ruling: every change stays queued with the held tests named and a
    /// bounded expiry. A GREEN_FLAKY hold names tests that passed only after a retry; an
    /// INFRA-BLOCKED hold names tests the host refused to measure on a run and its rerun. The
    /// hold notifies through the item's recorded notify target (the `held-green-flaky` or
    /// `held-infra-blocked` transition); on expiry the change is re-queued, never landed
    /// unruled and never held silently. `held` is what a green batch's GREEN_FLAKY hold
    /// validated, recorded so that an accepted ruling lands exactly that commit (see
    /// [`Self::act_on_rulings`]).
    /// Fire one event hook (5891), if configured: payload for the batch
    /// `prs`, with each change's head, shepherd and notify carried. Never
    /// waits, never fails the run (see [`crate::hooks`]).
    fn fire_hook(&self, event: &str, prs: &[i64], mut extra: serde_json::Value) {
        if !self.config.hooks.any() || self.simulating() {
            return;
        }
        let items = lock(&self.items);
        let mut entries = Vec::new();
        let mut allowed: Vec<i64> = Vec::new();
        for pr in prs {
            if let Some(item) = items.get(pr) {
                // `notify-only`: notify is the delivery for this verdict, so
                // the hook is skipped for this change (only when a notify
                // target will actually receive it; see `crate::hooks`).
                let effective = item.effective_notify_mode(self.config.notify_mode);
                if crate::hooks::hook_suppressed_by_notify(effective, event, &item.notify) {
                    continue;
                }
                allowed.push(*pr);
                entries.push(serde_json::json!({
                    "pr": pr, "head": item.head, "shepherd": item.shepherd,
                    "notify": item.notify, "title": item.title,
                    "notify_mode": effective.as_str(),
                }));
            } else {
                // No item record (a base move past the batch, say): the hook
                // is the only channel that can report it, so it fires.
                allowed.push(*pr);
            }
        }
        drop(items);
        if allowed.is_empty() {
            return;
        }
        if let Some(first) = entries.first() {
            extra["pr"] = first["pr"].clone();
            extra["head"] = first["head"].clone();
            extra["shepherd"] = first["shepherd"].clone();
            extra["notify"] = first["notify"].clone();
            extra["notify_mode"] = first["notify_mode"].clone();
        }
        extra["prs"] = serde_json::json!(allowed);
        extra["items"] = serde_json::json!(entries);
        crate::hooks::fire(&self.state.root, &self.config.hooks, event, extra);
    }

    fn hold_for_ruling(
        &self,
        candidate: &Candidate,
        hold: Hold,
        tests: &[TestId],
        held: Option<HeldCandidate>,
    ) -> Result<String, String> {
        let nodes: Vec<String> = tests.iter().map(ToString::to_string).collect();
        let until = retry_after_time(Duration::from_secs(
            self.config.validator.green_flaky_hold(),
        ));
        let (verdict, kind, why) = match hold {
            Hold::GreenFlaky => (
                String::new(),
                "held-green-flaky",
                "passed only after a retry",
            ),
            Hold::InfraBlocked => (
                crate::validate::INFRA_BLOCKED_MARKER.to_owned(),
                "held-infra-blocked",
                "the host refused every measurement of them on a run and on its rerun",
            ),
        };
        let label = hold.label();
        if !self.simulating() {
            let mut items = lock(&self.items);
            for pr in &candidate.prs {
                if let Some(item) = items.get_mut(pr) {
                    item.flaky_nodes = nodes.clone();
                    item.flaky_hold_until = until.clone();
                    item.hold_verdict = verdict.clone();
                    item.held_candidate = held.clone();
                    item.accepted = None;
                    item.deciding_report = self.run_dir.join("report.md").display().to_string();
                    item.deciding_failed.clear();
                    item.log(
                        kind,
                        format!(
                            "{label}: {} {why}; held for a ruling until {until}",
                            nodes.join(", ")
                        ),
                    );
                    self.state.save_item(item)?;
                }
            }
        }
        if matches!(hold, Hold::GreenFlaky) {
            self.fire_hook(
                "on_held",
                &candidate.prs,
                serde_json::json!({
                    "failing": nodes,
                    "detail": format!("{label}: held for a ruling until {until}"),
                }),
            );
        }
        self.event(
            kind,
            &format!(
                "{} held: {label} ({}) until {until}; not landed",
                list(&candidate.prs),
                nodes.join(", ")
            ),
        );
        Ok(until)
    }

    /// Release GREEN_FLAKY holds whose bounded wait expired: the changes are
    /// re-queued (their hold fields cleared), so a ruling that never arrives
    /// cannot stall the queue silently. A fresh GREEN_FLAKY result re-holds.
    fn release_expired_flaky_holds(&self) -> Result<(), String> {
        if self.simulating() {
            return Ok(());
        }
        let at = now();
        let expired: Vec<i64> = {
            let items = lock(&self.items);
            items
                .values()
                .filter(|item| {
                    item.status == ItemStatus::Queued
                        && !item.flaky_hold_until.is_empty()
                        && item.flaky_hold_until.as_str() <= at.as_str()
                })
                .map(|item| item.pr)
                .collect()
        };
        if expired.is_empty() {
            return Ok(());
        }
        let mut items = lock(&self.items);
        for pr in &expired {
            if let Some(item) = items.get_mut(pr) {
                let nodes = item.flaky_nodes.join(", ");
                let label = item.hold_label().to_owned();
                let (kind, without) = if item.hold_verdict.is_empty() {
                    ("green-flaky-hold-expired", "a ruling")
                } else if item.hold_verdict == crate::validate::SUSPECT_FLAKE_MARKER {
                    ("suspect-flake-hold-expired", "the rerun's verdict")
                } else {
                    ("infra-blocked-hold-expired", "a ruling")
                };
                item.clear_hold();
                item.log(
                    kind,
                    format!(
                        "{label} hold expired without {without} ({nodes}); re-queued for validation"
                    ),
                );
                self.state.save_item(item)?;
            }
        }
        self.event(
            "green-flaky-hold-expired",
            &format!(
                "{} re-queued after the hold-for-a-ruling bound",
                list(&expired)
            ),
        );
        Ok(())
    }

    /// What `candidate`, validated as `vid` of this run with `claim`, is: the record a hold
    /// keeps and a ruling lands.
    fn held_candidate(
        &self,
        candidate: &Candidate,
        claim: &ValidationClaim,
        vid: usize,
    ) -> HeldCandidate {
        let run = lock(&self.report).run.clone();
        let items = lock(&self.items);
        HeldCandidate {
            tip: candidate.tip.clone(),
            parent: candidate.parent.clone(),
            changes: candidate
                .prs
                .iter()
                .map(|pr| HeldChange {
                    pr: *pr,
                    head: items
                        .get(pr)
                        .map(|item| item.head.clone())
                        .unwrap_or_default(),
                })
                .collect(),
            prefixes: candidate.prefixes.clone(),
            claim: claim.clone(),
            run,
            validation: vid,
        }
    }

    /// Keep this run's green batch validations that did not land (a push that
    /// failed after its retries, or another stop with batches in flight) for
    /// the next run, replacing any kept entry for the same changes. An entry
    /// whose changes landed, were ejected, moved head, or are held for a ruling
    /// is dropped: only a plain green validation of still-queued heads is kept.
    fn save_kept_validations(&self, report: &RunReport) {
        if self.simulating() || self.options.dry_run {
            return;
        }
        let landed: BTreeSet<i64> = report
            .landed
            .iter()
            .flat_map(|landed| landed.prs.iter().copied())
            .collect();
        let ejected: BTreeSet<i64> = report.ejected.iter().map(|ejection| ejection.pr).collect();
        let items = lock(&self.items).clone();
        let change_still_valid = |change: &HeldChange| {
            items.get(&change.pr).is_some_and(|item| {
                item.status == ItemStatus::Queued
                    && item.head == change.head
                    && item.held_candidate.is_none()
                    && item.hold_verdict.is_empty()
                    && item.flaky_hold_until.is_empty()
            })
        };
        let still_valid = |kept: &KeptValidation| kept.changes.iter().all(change_still_valid);
        let mut kept: Vec<KeptValidation> = match self.state.kept_validations() {
            Ok(kept) => kept
                .into_iter()
                .filter(|entry| {
                    // A kept entry survives a prefix of its changes landing:
                    // landed changes at the validated head are its validated
                    // prefix, the rest must still be validly queued, and at
                    // least one change must remain (else the entry is spent).
                    entry.changes.iter().all(|change| {
                        change_still_valid(change)
                            || items.get(&change.pr).is_some_and(|item| {
                                item.status == ItemStatus::Landed && item.head == change.head
                            })
                    }) && entry
                        .changes
                        .iter()
                        .any(|change| !landed.contains(&change.pr))
                        && !entry.changes.iter().any(|change| {
                            !landed.contains(&change.pr) && ejected.contains(&change.pr)
                        })
                })
                .collect(),
            Err(error) => {
                self.event(
                    "kept-validations",
                    &format!("kept validations not read: {error}"),
                );
                Vec::new()
            }
        };
        let mut added: Vec<i64> = Vec::new();
        for validation in &report.validations {
            if validation.purpose != "batch" || !validation.green() || validation.prs.is_empty() {
                continue;
            }
            if validation
                .prs
                .iter()
                .any(|pr| landed.contains(pr) || ejected.contains(pr))
            {
                continue;
            }
            let entry = KeptValidation {
                tip: validation.commit.clone(),
                parent: validation.parent.clone(),
                changes: validation
                    .prs
                    .iter()
                    .map(|pr| HeldChange {
                        pr: *pr,
                        head: items
                            .get(pr)
                            .map(|item| item.head.clone())
                            .unwrap_or_default(),
                    })
                    .collect(),
                claim: ValidationClaim::new(
                    validation.selection.clone(),
                    validation.policy.clone(),
                    validation.commit.clone(),
                ),
                run: report.run.clone(),
                validation: validation.id,
            };
            if !still_valid(&entry) {
                continue;
            }
            kept.retain(|old| old.prs() != entry.prs());
            added.extend(entry.prs().iter().copied());
            kept.push(entry);
        }
        if let Err(error) = self.state.save_kept_validations(&kept) {
            self.event(
                "kept-validations",
                &format!("kept validations not saved: {error}"),
            );
        } else if !added.is_empty() {
            self.event(
                "kept-validations",
                &format!(
                    "{} kept green for the next run (the base has not moved under them)",
                    list(&added)
                ),
            );
        }
    }

    /// Land the green validations kept by an earlier stopped run, without
    /// validating again. Entries are checked in kept order. An entry is
    /// used when its already-landed changes are exactly an in-order prefix
    /// of its validated changes (each at the validated head), every other
    /// change is still queued at the validated head, the candidate rebuilt
    /// from the rest on the current base has exactly the validated tree,
    /// and the selection is the validated one. The tree check is the
    /// soundness check: what lands is a tree that was validated. Entries
    /// that no longer match are dropped (their changes are planned and
    /// validated as usual), as is any later entry whose remaining changes
    /// overlap a failed entry's; the rest stay kept. Returns why the run
    /// must stop, when a landing did.
    fn land_kept(&self) -> Result<Option<String>, String> {
        if self.simulating()
            || self.options.dry_run
            || !matches!(self.config.land.driver.as_str(), "push" | "command")
        {
            return Ok(None);
        }
        let mut kept = self.state.kept_validations()?;
        if kept.is_empty() {
            return Ok(None);
        }
        {
            let items = lock(&self.items);
            kept.retain(|entry| {
                entry.changes.iter().all(|change| {
                    items.get(&change.pr).is_some_and(|item| {
                        item.head == change.head
                            && matches!(item.status, ItemStatus::Queued | ItemStatus::Landed)
                    })
                }) && self.git.has_commit(&entry.tip)
            });
        }
        // Changes of an entry that failed its checks in this pass: a later
        // entry carrying any of them cannot match its validated prefix
        // either, so it goes to normal planning without being built.
        let mut failed: BTreeSet<i64> = BTreeSet::new();
        loop {
            if kept.is_empty() {
                break;
            }
            let base = self.current_base()?;
            let entry = kept.remove(0);
            // Split the validated changes into the landed prefix and the
            // queued remainder.
            let (prefix, prs): (Vec<i64>, Vec<i64>) = {
                let items = lock(&self.items);
                let mut prefix = Vec::new();
                let mut rest = Vec::new();
                let mut broken = false;
                for change in &entry.changes {
                    let landed_here = items.get(&change.pr).is_some_and(|item| {
                        item.status == ItemStatus::Landed && item.head == change.head
                    });
                    if rest.is_empty() && !broken && landed_here {
                        prefix.push(change.pr);
                    } else {
                        rest.push(change.pr);
                        if landed_here {
                            broken = true;
                        }
                    }
                }
                if broken {
                    (Vec::new(), entry.prs())
                } else {
                    (prefix, rest)
                }
            };
            if prs.is_empty() {
                // Fully landed already: the entry is spent.
                self.state.save_kept_validations(&kept)?;
                continue;
            }
            let usable = {
                let items = lock(&self.items);
                !prs.iter().any(|pr| failed.contains(pr))
                    && prs.iter().all(|pr| {
                        items.get(pr).is_some_and(|item| {
                            item.status == ItemStatus::Queued
                                && entry
                                    .changes
                                    .iter()
                                    .find(|change| change.pr == *pr)
                                    .is_some_and(|change| item.head == change.head)
                        })
                    })
            };
            if !usable {
                failed.extend(prs.iter().copied());
                self.event(
                    "kept-validations",
                    &format!(
                        "{} no longer matches its kept validated prefix; validating it again",
                        list(&entry.prs())
                    ),
                );
                self.state.save_kept_validations(&kept)?;
                continue;
            }
            let (candidate, _) = match self.build(&base, &prs) {
                Ok(built) => built,
                Err(error) => {
                    kept.insert(0, entry);
                    self.state.save_kept_validations(&kept)?;
                    return Err(error);
                }
            };
            if candidate.prs != prs
                || self.git.tree_of(&candidate.tip)? != self.git.tree_of(&entry.tip)?
            {
                failed.extend(prs.iter().copied());
                self.event(
                    "kept-validations",
                    &format!(
                        "{} no longer builds to the kept validated tree; validating it again",
                        list(&prs)
                    ),
                );
                self.state.save_kept_validations(&kept)?;
                continue;
            }
            let chosen = self.select(&candidate.tip, &candidate.parent)?;
            if chosen.selection != entry.claim.selection {
                failed.extend(prs.iter().copied());
                self.event(
                    "kept-validations",
                    &format!(
                        "{} selects different tests than the kept validation; validating it again",
                        list(&prs)
                    ),
                );
                self.state.save_kept_validations(&kept)?;
                continue;
            }
            let claim = ValidationClaim::new(
                chosen.selection.clone(),
                entry.claim.policy.clone(),
                candidate.tip.clone(),
            );
            let note = if prefix.is_empty() {
                format!(
                    "validated in run {} as v{} and kept from that run; the base has not moved \
                     under it and its tree and selection are unchanged",
                    entry.run, entry.validation
                )
            } else {
                format!(
                    "validated in run {} as v{} and kept from that run; its validated prefix \
                     {} has landed and the rest builds to the validated tree with the \
                     validated selection",
                    entry.run,
                    entry.validation,
                    list(&prefix)
                )
            };
            match self.land_with(&candidate, claim, Vec::new(), BTreeSet::new(), Some(&note))? {
                BatchOutcome::Done => {
                    self.event(
                        "kept-validations",
                        &format!(
                            "{} landed on the kept validation from run {}",
                            list(&prs),
                            entry.run
                        ),
                    );
                    self.state.save_kept_validations(&kept)?;
                }
                BatchOutcome::BaseMoved(_) => {
                    self.event(
                        "kept-validations",
                        &format!(
                            "{}: the base moved under the kept validation; validating it again",
                            list(&prs)
                        ),
                    );
                    self.state.save_kept_validations(&kept)?;
                }
                BatchOutcome::Ejected(_) => {
                    self.state.save_kept_validations(&kept)?;
                }
                BatchOutcome::Withdrawn(reason) => {
                    self.event("kept-validations", &reason);
                    self.state.save_kept_validations(&kept)?;
                }
                BatchOutcome::Stop(reason, _)
                | BatchOutcome::Deferred(reason, _)
                | BatchOutcome::RefusedDeferred(reason) => {
                    kept.insert(0, entry);
                    self.state.save_kept_validations(&kept)?;
                    return Ok(Some(reason));
                }
            }
        }
        self.state.save_kept_validations(&kept)?;
        Ok(None)
    }

    /// The known-flaky list (see [`crate::known_flaky`]); `None`, with an event, when it cannot
    /// be read, so that every GREEN_FLAKY result is held as if no test were on it.
    fn known_flaky_list(&self) -> Option<crate::known_flaky::KnownFlaky> {
        match crate::known_flaky::load(&self.state.root) {
            Ok(list) => Some(list),
            Err(error) => {
                self.event(
                    KNOWN_FLAKY,
                    &format!(
                        "{error}; GREEN_FLAKY results are held as if no test were on the list"
                    ),
                );
                None
            }
        }
    }

    /// The known-flaky list's standing ruling on `ran`: `Some` when it is green only after
    /// retries and every test it retried is on the list, naming the entries' authors and the
    /// issues tracking the tests.
    fn known_flaky(&self, ran: &Ran) -> Option<Ruling> {
        if !ran.green() || ran.flaky_passes.is_empty() {
            return None;
        }
        let list = self.known_flaky_list()?;
        let covered = list.cover_all(&ran.flaky_passes)?;
        let mut by: Vec<&str> = covered.iter().map(|(_, entry)| entry.by.as_str()).collect();
        by.sort_unstable();
        by.dedup();
        Some(Ruling {
            by: format!("the known-flaky list ({})", by.join(", ")),
            reason: covered
                .iter()
                .map(|(test, entry)| {
                    if entry.test == test.to_string() {
                        format!("{test}: {}", entry.issue)
                    } else {
                        format!("{test} as {}: {}", entry.test, entry.issue)
                    }
                })
                .collect::<Vec<_>>()
                .join("; "),
            at: covered
                .iter()
                .map(|(_, entry)| entry.added_at.clone())
                .max()
                .unwrap_or_default(),
        })
    }

    /// The accepted rulings waiting (`merge-queue accept-flaky`), one per held batch, read from
    /// the item records and taken into this run's copy of them. A batch with a change in `busy`
    /// waits. Shadow and dry runs act on no ruling; records that cannot be read hold none.
    fn accepted_rulings(&self, busy: &BTreeSet<i64>) -> Vec<Accepted> {
        if self.simulating() {
            return Vec::new();
        }
        let records = match self.state.items() {
            Ok(records) => records,
            Err(error) => {
                self.event(
                    ACCEPT_FLAKY,
                    &format!("cannot read the queue for rulings: {error}; they wait"),
                );
                return Vec::new();
            }
        };
        let mut rulings: Vec<Accepted> = Vec::new();
        let mut items = lock(&self.items);
        for item in records {
            if item.status != ItemStatus::Queued || busy.contains(&item.pr) {
                continue;
            }
            let (Some(held), Some(ruling)) = (item.held_candidate.clone(), item.accepted.clone())
            else {
                continue;
            };
            if !rulings.iter().any(|known| known.held.tip == held.tip) {
                rulings.push(Accepted {
                    held,
                    ruling,
                    flaky: item.flaky_nodes.clone(),
                });
            }
            items.insert(item.pr, item);
        }
        rulings.retain(|accepted| accepted.held.prs().iter().all(|pr| !busy.contains(pr)));
        rulings
    }

    /// Act on accepted rulings: land each held candidate at exactly the commit validated, when
    /// every change of it is still queued at the head validated with the ruling on it, the base
    /// is still the commit it was built on, and the commit is still in the repository; otherwise
    /// return the batch to the queue for a new validation. `flights` are the batches in flight,
    /// built on that same base without the held batch: a landing cancels them first, and their
    /// changes go back to `pending`. Each ruling's outcome goes to the decision log. Returns why
    /// the run must stop, when a landing left the base to be checked by hand.
    fn act_on_rulings(
        &self,
        rulings: Vec<Accepted>,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<Option<String>, String> {
        for accepted in rulings {
            let held = &accepted.held;
            let prs = held.prs();
            let candidate = match self.ruled_candidate(held)? {
                Ok(candidate) => candidate,
                Err(why) => {
                    self.return_ruled(&accepted, &why)?;
                    continue;
                }
            };
            if !flights.is_empty() {
                let cancelled: Vec<i64> = flights
                    .iter()
                    .flat_map(|flight| flight.candidate.prs.iter().copied())
                    .collect();
                self.event(
                    ACCEPT_FLAKY,
                    &format!(
                        "cancelling {} in flight: built on {} without {}, which lands first",
                        list(&cancelled),
                        short(&held.parent),
                        list(&prs)
                    ),
                );
                self.discard(flights, rx, pending, "an accepted ruling lands first");
                // discard() keeps disjoint roots, but a root built on
                // the held batch's base without it can never land as
                // built once it lands (#1272 held-dependent-after):
                // remove every remaining flight the same way, cancel
                // it (which retires its donor job), remember it for a
                // late receipt (discarded, never ejecting), and
                // requeue its changes to rebuild on the new base.
                {
                    let mut reasons: BTreeMap<u64, String> = BTreeMap::new();
                    while let Some(flight) = flights.pop_front() {
                        reasons.insert(flight.id, "an accepted ruling lands first".to_owned());
                        flight.cancel.store(true, Ordering::Relaxed);
                        if flight.probe_for.is_none() {
                            pending.push_front(flight.candidate.prs.clone());
                        }
                    }
                    lock(&self.dropped_flights).extend(reasons);
                }
            }
            let note = format!(
                "{} passes ({}) accepted by {}: {}; validated in run {} as v{}",
                crate::validate::FLAKY_MARKER,
                accepted.flaky.join(", "),
                accepted.ruling.by,
                accepted.ruling.reason,
                held.run,
                held.validation
            );
            let flaky: BTreeSet<TestId> = accepted
                .flaky
                .iter()
                .filter_map(|test| TestId::parse(test).ok())
                .collect();
            self.event(
                ACCEPT_FLAKY,
                &format!(
                    "landing {} at {}, validated in run {} as v{}: the base is still {}",
                    list(&prs),
                    short(&held.tip),
                    held.run,
                    held.validation,
                    short(&held.parent)
                ),
            );
            match self.land_with(
                &candidate,
                held.claim.clone(),
                Vec::new(),
                flaky,
                Some(&note),
            )? {
                BatchOutcome::Done => {
                    {
                        let mut items = lock(&self.items);
                        for pr in &prs {
                            if let Some(item) = items.get_mut(pr) {
                                item.clear_hold();
                                self.state.save_item(item)?;
                            }
                        }
                    }
                    self.log_ruling(ACCEPT_FLAKY, &accepted, "landed", "");
                }
                BatchOutcome::Stop(reason, unlanded) if unlanded.is_empty() => {
                    self.log_ruling(ACCEPT_FLAKY, &accepted, "stopped", &reason);
                    return Ok(Some(reason));
                }
                BatchOutcome::BaseMoved(_) => {
                    self.return_ruled(&accepted, "the base moved while it was landing")?;
                }
                BatchOutcome::Ejected(_) => {
                    self.log_ruling(
                        ACCEPT_FLAKY,
                        &accepted,
                        "ejected",
                        "push rule violation at landing",
                    );
                }
                BatchOutcome::Withdrawn(reason) => {
                    self.log_ruling(ACCEPT_FLAKY, &accepted, "withdrawn", &reason);
                }
                BatchOutcome::Stop(reason, _)
                | BatchOutcome::Deferred(reason, _)
                | BatchOutcome::RefusedDeferred(reason) => {
                    self.return_ruled(&accepted, &reason)?;
                }
            }
        }
        Ok(None)
    }

    /// The candidate an accepted ruling lands, or why it cannot land as validated any more.
    fn ruled_candidate(&self, held: &HeldCandidate) -> Result<Result<Candidate, String>, String> {
        {
            let items = lock(&self.items);
            for change in &held.changes {
                let pr = change.pr;
                let why = match items.get(&pr) {
                    None => format!("#{pr} is not in the queue"),
                    Some(item) if item.status != ItemStatus::Queued => {
                        format!("#{pr} is {} now", item.status.as_str())
                    }
                    Some(item) if item.head != change.head => format!(
                        "#{pr}'s head moved from {} to {}",
                        short(&change.head),
                        short(&item.head)
                    ),
                    Some(item)
                        if item.accepted.is_none()
                            || item
                                .held_candidate
                                .as_ref()
                                .is_none_or(|other| other.tip != held.tip) =>
                    {
                        format!("#{pr} is no longer held in this batch with the ruling on it")
                    }
                    Some(_) => continue,
                };
                return Ok(Err(why));
            }
        }
        let base = self.current_base()?;
        if base != held.parent {
            return Ok(Err(format!(
                "the base moved from {} to {} since {} was validated",
                short(&held.parent),
                short(&base),
                short(&held.tip)
            )));
        }
        if self
            .git
            .run(&["cat-file", "-e", &format!("{}^{{commit}}", held.tip)])
            .is_err()
        {
            return Ok(Err(format!(
                "the validated commit {} is no longer in the queue's repository",
                short(&held.tip)
            )));
        }
        Ok(Ok(Candidate {
            prs: held.prs(),
            parent: held.parent.clone(),
            base: held.parent.clone(),
            tip: held.tip.clone(),
            prefixes: held.prefixes.clone(),
        }))
    }

    /// Return an accepted batch that cannot land as validated to the queue: its hold and the
    /// ruling are cleared, so it is planned and validated again, and the outcome is logged.
    fn return_ruled(&self, accepted: &Accepted, why: &str) -> Result<(), String> {
        let prs = accepted.held.prs();
        {
            let mut items = lock(&self.items);
            for pr in &prs {
                let Some(item) = items.get_mut(pr) else {
                    continue;
                };
                if item.status != ItemStatus::Queued {
                    continue;
                }
                item.clear_hold();
                item.log(
                    "accepted-flaky-requeued",
                    format!(
                        "the ruling by {} cannot land {} as validated: {why}; validated again",
                        accepted.ruling.by,
                        short(&accepted.held.tip)
                    ),
                );
                self.state.save_item(item)?;
            }
        }
        self.event(
            ACCEPT_FLAKY,
            &format!(
                "{} back in the queue for a new validation: {why}",
                list(&prs)
            ),
        );
        self.log_ruling(ACCEPT_FLAKY, accepted, "requeued", why);
        Ok(())
    }

    /// Append a ruling's outcome to the decision log (see [`crate::decisions::RulingRecord`]).
    /// Like the rest of the log it is an observation: a failure to write it is reported and
    /// never fails the run.
    fn log_ruling(&self, kind: &str, accepted: &Accepted, outcome: &str, detail: &str) {
        if self.simulating() {
            return;
        }
        let held = &accepted.held;
        let record = crate::decisions::RulingRecord {
            schema: crate::decisions::RULING_SCHEMA.to_owned(),
            ruling: kind.to_owned(),
            prs: held.prs(),
            heads: held
                .changes
                .iter()
                .map(|change| change.head.clone())
                .collect(),
            commit: held.tip.clone(),
            base: held.parent.clone(),
            flaky: accepted.flaky.clone(),
            by: accepted.ruling.by.clone(),
            reason: accepted.ruling.reason.clone(),
            ruled_at: accepted.ruling.at.clone(),
            outcome: outcome.to_owned(),
            detail: detail.to_owned(),
            validated_in: format!("{} v{}", held.run, held.validation),
            run: lock(&self.report).run.clone(),
            at: now(),
        };
        if let Err(error) = crate::decisions::append_ruling(&self.state.root, &record) {
            self.event("decisions", &format!("ruling not logged: {error}"));
        }
    }

    /// When admission refused `flight`'s validation and its retries are not used up, count the
    /// retry, say so, clear the result, and return the job that validates the candidate again,
    /// with the backoff to wait first. The caller starts it in the flight's place, like any
    /// batch: a refusal says nothing about the candidate, so the batches built on it stay, and
    /// the run goes on taking requests, landing and filling the window meanwhile. Each attempt
    /// is its own validation record (refused attempts are visible, never counted as green or
    /// red). `None` leaves the refusal as the flight's result: it defers the batch once the
    /// batch is decided.
    ///
    /// The retries are counted afresh once the flight is the head (`at_head`): a batch whose
    /// retries ran out behind the head may wait there for the whole of the head's validation,
    /// and the refusal it holds by then is too old to defer it on.
    fn refused_again(&self, flight: &mut Flight, at_head: bool) -> Option<(Job, Duration)> {
        let Some(Ok((_, ran))) = flight.result.as_ref() else {
            return None;
        };
        if !ran.refused() {
            return None;
        }
        // A batch holding a change withdrawn while it validated is never
        // retried: its result could never land (see `drop_withdrawn_flights`,
        // which decides it as withdrawn).
        if self.withdrawn_pr(&flight.candidate.prs).is_some() {
            return None;
        }
        if at_head && !flight.head_round {
            flight.head_round = true;
            flight.retries = 0;
        }
        let retries = self.config.validator.refusal_retries();
        if flight.retries as usize >= retries {
            return None;
        }
        let delay = refusal_backoff(flight.retries, self.config.validator.refusal_backoff());
        flight.retries += 1;
        self.event(
            "validation-refused",
            &format!(
                "{} refused ({}); retry {} of {retries} after {}s, beside the run",
                list(&flight.candidate.prs),
                refusal_detail(ran),
                flight.retries,
                delay.as_secs()
            ),
        );
        flight.result = None;
        Some((
            batch_job(
                &flight.candidate,
                &flight.chosen,
                flight.speculation,
                self.all_peripheral(&flight.candidate.prs),
                flight.rooted,
            ),
            delay,
        ))
    }

    /// The first of `prs` a recorded request withdraws, if any. A run holds
    /// the writer lock, so a withdrawal that arrives mid-run is only
    /// recorded; this is how the run notices it before the run ends.
    fn withdrawn_pr(&self, prs: &[i64]) -> Option<i64> {
        let withdrawn = crate::intake::pending_withdrawals(self.state);
        prs.iter().copied().find(|pr| withdrawn.contains(pr))
    }

    /// Drop every in-flight batch holding a change withdrawn while it
    /// validated: cancel its validation (which cancels its donor job),
    /// cancel any culprit-search probes that follow it, and take it out of
    /// the window at once, so a disjoint root that jumped over it becomes
    /// decidable as with a held item. The withdrawn changes are not
    /// requeued (their recorded withdrawal is applied when the run ends);
    /// changes built on the withdrawn batch's tree go back to the front of
    /// `pending` to be rebuilt, and changes that depend on a withdrawn
    /// change are set aside for the rest of the run. Nothing here waits
    /// for a dropped validation to report: a root it releases must not
    /// wait for the withdrawn batch's validator to return. The dropped
    /// flights are remembered in `dropped_flights`, so a result that
    /// arrives for one later is discarded with its reason (#1103).
    fn drop_withdrawn_flights(
        &self,
        flights: &mut VecDeque<Flight>,
        pending: &mut VecDeque<Vec<i64>>,
    ) {
        let withdrawn = crate::intake::pending_withdrawals(self.state);
        if withdrawn.is_empty() {
            return;
        }
        let mut kept: VecDeque<Flight> = VecDeque::new();
        let mut dropped: Vec<Flight> = Vec::new();
        // Why each dropped flight was dropped, for its late result.
        let mut reasons: BTreeMap<u64, String> = BTreeMap::new();
        // A stacked batch built on a dropped batch's tree cannot land as
        // built either: it follows the drop, to be rebuilt.
        let mut tree_broken = false;
        while let Some(flight) = flights.pop_front() {
            let holds_withdrawn = flight.candidate.prs.iter().any(|pr| withdrawn.contains(pr));
            if flight.probe_for.is_some() {
                // A probe is never a batch: it follows its red batch (see
                // `follow_dropped_reds` below).
                kept.push_back(flight);
            } else if holds_withdrawn || (tree_broken && !flight.rooted) {
                if !flight.rooted {
                    tree_broken = true;
                }
                reasons.insert(
                    flight.id,
                    if holds_withdrawn {
                        "its change was withdrawn while it validated".to_owned()
                    } else {
                        "it was built on a withdrawn batch".to_owned()
                    },
                );
                dropped.push(flight);
            } else {
                kept.push_back(flight);
            }
        }
        if dropped.is_empty() {
            *flights = kept;
            return;
        }
        let kept = follow_dropped_reds(kept, &mut dropped);
        for flight in &dropped {
            reasons
                .entry(flight.id)
                .or_insert_with(|| "it was dropped with a withdrawn batch".to_owned());
            flight.cancel.store(true, Ordering::Relaxed);
        }
        lock(&self.dropped_flights).extend(reasons);
        let mut withdrawn_prs: Vec<i64> = Vec::new();
        for flight in dropped.into_iter().rev() {
            if flight.probe_for.is_some() {
                continue;
            }
            let (gone, rest): (Vec<i64>, Vec<i64>) = flight
                .candidate
                .prs
                .into_iter()
                .partition(|pr| withdrawn.contains(pr));
            withdrawn_prs.extend(gone);
            if !rest.is_empty() {
                pending.push_front(rest);
            }
        }
        *flights = kept;
        for pr in &withdrawn_prs {
            self.drop_dependents_because(*pr, pending, &format!("depend on withdrawn #{pr}"));
        }
        self.event(
            "withdrawn",
            &format!(
                "{} withdrawn while validating; its batch leaves the window \
                 (the withdrawal is applied when this run ends)",
                list(&withdrawn_prs)
            ),
        );
    }

    /// Start `job`, `flight`'s validation again, on a thread of `scope` once `delay` has passed,
    /// unless the flight is cancelled first. Its result comes on `tx` under the flight's id, as
    /// the first one did.
    fn start_again<'scope, 'env>(
        &'env self,
        scope: &'scope std::thread::Scope<'scope, 'env>,
        tx: &mpsc::Sender<(u64, JobResult)>,
        flight: &Flight,
        job: Job,
        delay: Duration,
    ) {
        let tx = tx.clone();
        let cancel = Arc::clone(&flight.cancel);
        let id = flight.id;
        scope.spawn(move || {
            let result = if wait_unless_cancelled(delay, &cancel) {
                self.validate_one(job, &cancel)
            } else {
                Err(format!(
                    "the retry of {} was cancelled before it started",
                    list(&job.prs)
                ))
            };
            let _ = tx.send((id, result));
        });
    }

    fn requeue(&self, prs: &[i64], why: &str) {
        let prs: Vec<i64> = {
            let mut excluded = lock(&self.excluded);
            prs.iter()
                .copied()
                .filter(|pr| excluded.insert(*pr))
                .collect()
        };
        if prs.is_empty() {
            return;
        }
        lock(&self.report).requeued.extend(prs.iter().copied());
        self.event("requeue", &format!("{}: {why}", list(&prs)));
    }

    /// Set aside every change depending (transitively) on `pr` and drop it from `pending`.
    fn drop_dependents(&self, pr: i64, pending: &mut VecDeque<Vec<i64>>) {
        self.drop_dependents_because(pr, pending, &format!("depend on ejected #{pr}"));
    }

    /// [`Self::drop_dependents`], saying `why` they are set aside.
    fn drop_dependents_because(&self, pr: i64, pending: &mut VecDeque<Vec<i64>>, why: &str) {
        let deps = lock(&self.deps).clone();
        let mut dropped = BTreeSet::from([pr]);
        loop {
            let more: Vec<i64> = deps
                .iter()
                .filter(|(after, befores)| {
                    !dropped.contains(*after) && !befores.is_disjoint(&dropped)
                })
                .map(|(after, _)| *after)
                .collect();
            if more.is_empty() {
                break;
            }
            dropped.extend(more);
        }
        dropped.remove(&pr);
        for batch in pending.iter_mut() {
            batch.retain(|p| !dropped.contains(p));
        }
        pending.retain(|batch| !batch.is_empty());
        let dropped: Vec<i64> = dropped.into_iter().collect();
        self.requeue(&dropped, why);
    }

    /// Combine `prs` onto `parent`. Excluded changes are skipped; changes whose dependencies
    /// were skipped are set aside; changes that do not combine are returned for ejection.
    fn build(&self, parent: &str, prs: &[i64]) -> Result<(Candidate, Uncombined), String> {
        let items = lock(&self.items).clone();
        let deps = lock(&self.deps).clone();
        let mut skipped = lock(&self.excluded).clone();
        let mut exclude_heads: Vec<String> = items
            .values()
            .filter(|item| item.status == ItemStatus::Landed)
            .map(|item| item.head.clone())
            .collect();
        exclude_heads.extend(lock(&self.landed_heads).iter().cloned());
        // A batch built on the candidate of the batch beneath it in the window carries rebased
        // copies of that batch's changes (and of the batches below it) before they land. As
        // with landed changes, their commits are not replayed again, and a change stacked on one
        // of them is recounted from its head.
        let beneath: Vec<i64> = lock(&self.carried).get(parent).cloned().unwrap_or_default();
        let beneath_heads: Vec<(i64, String)> = beneath
            .iter()
            .filter_map(|pr| items.get(pr).map(|item| (*pr, item.head.clone())))
            .collect();
        exclude_heads.extend(beneath_heads.iter().map(|(_, head)| head.clone()));
        let mut tip = parent.to_owned();
        let mut kept: Vec<i64> = Vec::new();
        let mut prefixes = Vec::new();
        let mut generator_ok: BTreeSet<String> = BTreeSet::new();
        let mut conflicts = Vec::new();
        let mut held = Vec::new();
        let regen = self.config.regenerate.clone();
        // Recount pre-check: a change whose pins cannot be recounted is
        // skipped from this batch (it stays queued) with a named reason;
        // the batch itself never fails for one change. Deltas of the
        // surviving changes drive the per-prefix recount below.
        let recount = self.config.recount_pins;
        let mut base_text: Option<String> = None;
        let mut accepted: BTreeMap<i64, BTreeMap<(String, usize), i64>> = BTreeMap::new();
        let mut applied: BTreeMap<(String, usize), i64> = BTreeMap::new();
        // Changes recounted against an earlier change of this batch (stacked on it, or contained
        // in it), by that change: they cannot land without it.
        let mut stacked_on: BTreeMap<i64, i64> = BTreeMap::new();
        if recount {
            base_text = self.git.show_file(parent, crate::recount::PIN_PATH)?;
            let base_pins = base_text
                .as_deref()
                .map(|text| crate::recount::parse_pins(text).pins)
                .unwrap_or_default();
            let base_map: BTreeMap<(String, usize), u64> = crate::recount::keys(&base_pins)
                .into_iter()
                .zip(base_pins.iter().map(|pin| pin.value))
                .collect();
            let mut running: BTreeMap<(String, usize), i64> = base_map
                .iter()
                .map(|(key, value)| (key.clone(), *value as i64))
                .collect();
            applied = running.clone();
            let mut skips: Vec<(i64, String)> = Vec::new();
            // Accepted changes in batch order, with their deltas, their head values and the
            // commit the deltas are measured from, for the changes stacked on them.
            type Accepted = (
                i64,
                BTreeMap<(String, usize), i64>,
                BTreeMap<(String, usize), u64>,
                String,
            );
            let mut earlier: Vec<Accepted> = Vec::new();
            // Heads of changes that already landed, and how to name them.
            let mut landed: Vec<(String, String)> = items
                .values()
                .filter(|item| item.status == ItemStatus::Landed)
                .map(|item| (item.head.clone(), format!("#{}", item.pr)))
                .collect();
            for head in lock(&self.landed_heads).iter() {
                if !landed.iter().any(|(seen, _)| seen == head) {
                    landed.push((head.clone(), short(head).to_owned()));
                }
            }
            // Those the batches beneath carry and that have not landed yet.
            let mut landing: Vec<&str> = Vec::new();
            for (pr, head) in &beneath_heads {
                if !landed.iter().any(|(seen, _)| seen == head) {
                    landed.push((head.clone(), format!("#{pr}")));
                    landing.push(head);
                }
            }
            let carried_below = |head: &str| landing.contains(&head);
            for pr in prs {
                if skipped.contains(pr) {
                    continue;
                }
                let head = items[pr].head.clone();
                // The change's deltas, measured from its merge base with the batch base, or
                // from the head of a change that already landed and that this head is stacked
                // on: a rebase lands a copy of that change, so the merge base predates it while
                // the base already counts its pin edits. Also the values there and at the head,
                // that commit, and how to name it.
                type Versions = (
                    BTreeMap<(String, usize), i64>,
                    BTreeMap<(String, usize), u64>,
                    BTreeMap<(String, usize), u64>,
                    String,
                    String,
                    Vec<crate::recount::HonouredRemoval>,
                    Option<String>,
                );
                let versions = (|| -> Result<Versions, String> {
                    let mergebase = self
                        .git
                        .merge_base(parent, &head)
                        .map_err(|error| format!("no merge base with the batch base: {error}"))?;
                    let added: BTreeSet<String> = self
                        .git
                        .run(&["rev-list", &format!("{parent}..{head}")])?
                        .lines()
                        .map(str::to_owned)
                        .collect();
                    let mut under: Vec<&(String, String)> = Vec::new();
                    for candidate in &landed {
                        if added.contains(&candidate.0)
                            && self.git.is_ancestor(&mergebase, &candidate.0)?
                        {
                            under.push(candidate);
                        }
                    }
                    let mut nearest: Vec<&(String, String)> = Vec::new();
                    for candidate in &under {
                        let mut covered = false;
                        for other in &under {
                            if other.0 != candidate.0
                                && self.git.is_ancestor(&candidate.0, &other.0)?
                            {
                                covered = true;
                                break;
                            }
                        }
                        if !covered {
                            nearest.push(candidate);
                        }
                    }
                    let (reference, label) = match nearest.as_slice() {
                        [] => (mergebase, "the merge base".to_owned()),
                        [(landed_head, name)] if carried_below(landed_head) => (
                            landed_head.clone(),
                            format!("the head of {name}, which the batch beneath carries"),
                        ),
                        [(landed_head, name)] => (
                            landed_head.clone(),
                            format!("the head of {name}, which landed"),
                        ),
                        several => {
                            let names: Vec<&str> =
                                several.iter().map(|(_, name)| name.as_str()).collect();
                            let how = if several.iter().any(|(head, _)| carried_below(head)) {
                                "landed or are landing"
                            } else {
                                "landed"
                            };
                            return Err(format!(
                                "its head contains {}, which {how} separately; rebase it onto the base",
                                names.join(" and ")
                            ));
                        }
                    };
                    let from_text = self.git.show_file(&reference, crate::recount::PIN_PATH)?;
                    let head_text = self.git.show_file(&head, crate::recount::PIN_PATH)?;
                    // An exact change is never recounted: it lands as submitted,
                    // pins and all (or with none), and is never rewritten.
                    if items[pr].exact {
                        return Ok((
                            BTreeMap::new(),
                            crate::recount::values(from_text.as_deref()),
                            crate::recount::values(head_text.as_deref()),
                            reference,
                            label,
                            Vec::new(),
                            None,
                        ));
                    }
                    // Removal and retirement declarations ride the head commit
                    // message, like decrease declarations; reading them needs
                    // the message only when the pin file actually changed (or
                    // went away) across this change.
                    let (removals, unreadable_removals, retired) = if from_text.is_some()
                        && from_text != head_text
                    {
                        let message = self.git.message(&head)?;
                        let (removals, unreadable) = if base_text.is_some() && head_text.is_some() {
                            crate::recount::declared_removals(&message)
                        } else {
                            (Vec::new(), Vec::new())
                        };
                        let retired = if head_text.is_none() {
                            crate::recount::declared_retirement(&message)
                        } else {
                            None
                        };
                        (removals, unreadable, retired)
                    } else {
                        (Vec::new(), Vec::new(), None)
                    };
                    // The whole pin file is gone at the head: only a declared
                    // retirement recounts that to nothing.
                    if head_text.is_none() && from_text.is_some() {
                        return match retired {
                            Some(_) => Ok((
                                BTreeMap::new(),
                                crate::recount::values(from_text.as_deref()),
                                crate::recount::values(head_text.as_deref()),
                                reference,
                                label,
                                Vec::new(),
                                retired,
                            )),
                            None => Err(format!(
                                "pin file {} is deleted at {}; an undeclared retirement is refused: declare it with a `{}: <reason>` trailer on the head commit",
                                crate::recount::PIN_PATH,
                                short(&head),
                                crate::recount::RETIRED_TRAILER
                            )),
                        };
                    }
                    let (delta, honoured_removals) = crate::recount::change_deltas(
                        base_text.as_deref(),
                        from_text.as_deref(),
                        head_text.as_deref(),
                        &removals,
                        &unreadable_removals,
                    )?;
                    Ok((
                        delta,
                        crate::recount::values(from_text.as_deref()),
                        crate::recount::values(head_text.as_deref()),
                        reference,
                        label,
                        honoured_removals,
                        None,
                    ))
                })();
                let (full, from_values, head_values, from, from_label, honoured_removals, retired) =
                    match versions {
                        Ok(versions) => versions,
                        Err(detail) => {
                            skips.push((*pr, format!("recount-pins refused: {detail}")));
                            continue;
                        }
                    };
                // A head that contains an earlier accepted change's head carries that change's
                // pin edits too, so it is measured against the nearest such head; a head that an
                // earlier change already contains adds nothing. Several nearest heads, none
                // stacked on another, cannot be told apart: that change waits for them to land.
                let mut container = None;
                let mut beneath: Vec<&Accepted> = Vec::new();
                for accepted_change in &earlier {
                    let other = &items[&accepted_change.0].head;
                    if self.git.is_ancestor(&head, other)? {
                        container.get_or_insert(accepted_change.0);
                    } else if self.git.is_ancestor(other, &head)?
                        && !beneath.iter().any(|seen| items[&seen.0].head == *other)
                    {
                        beneath.push(accepted_change);
                    }
                }
                let mut nearest: Vec<&Accepted> = Vec::new();
                for candidate in &beneath {
                    let mut covered = false;
                    for other in &beneath {
                        if other.0 != candidate.0
                            && self
                                .git
                                .is_ancestor(&items[&candidate.0].head, &items[&other.0].head)?
                        {
                            covered = true;
                            break;
                        }
                    }
                    if !covered {
                        nearest.push(candidate);
                    }
                }
                let (delta, reference, from_values, on) = match (container, nearest.as_slice()) {
                    (Some(on), _) => (
                        BTreeMap::new(),
                        format!("#{on}'s head"),
                        head_values.clone(),
                        Some(on),
                    ),
                    (None, []) => (full.clone(), from_label, from_values, None),
                    // Both deltas count from the same commit, so the difference is this
                    // change's own.
                    (None, [(on, on_full, on_values, on_from)]) if *on_from == from => (
                        crate::recount::subtract(&full, on_full),
                        format!("#{on}'s head"),
                        on_values.clone(),
                        Some(*on),
                    ),
                    (None, [(on, _, _, _)]) => {
                        skips.push((
                            *pr,
                            format!(
                                "recount-pins refused: it is stacked on #{on} from this batch, but their pins are counted from different commits; it is recounted once #{on} lands"
                            ),
                        ));
                        continue;
                    }
                    (None, several) => {
                        let names: Vec<String> = several
                            .iter()
                            .map(|(on, _, _, _)| format!("#{on}"))
                            .collect();
                        skips.push((
                            *pr,
                            format!(
                                "recount-pins refused: its head contains {} from this batch, and neither is stacked on the other; it is recounted once they land",
                                names.join(" and ")
                            ),
                        ));
                        continue;
                    }
                };
                // A decrease lands only as the head commit declares it.
                let message = if delta.values().any(|d| *d < 0) {
                    match self.git.message(&head) {
                        Ok(message) => message,
                        Err(detail) => {
                            skips.push((*pr, format!("recount-pins refused: {detail}")));
                            continue;
                        }
                    }
                } else {
                    String::new()
                };
                let (declared, unreadable) = crate::recount::declared_decreases(&message);
                match crate::recount::check_decreases(
                    &delta,
                    &base_map,
                    &running,
                    &from_values,
                    &reference,
                    &head_values,
                    &declared,
                    &unreadable,
                ) {
                    Err(detail) => {
                        skips.push((*pr, format!("recount-pins refused: {detail}")));
                    }
                    Ok(honoured) => {
                        for (key, d) in &delta {
                            *running.entry(key.clone()).or_insert(0) += d;
                        }
                        if let Some(on) = on {
                            stacked_on.insert(*pr, on);
                        }
                        self.record_pin_decreases(
                            *pr,
                            &honoured,
                            &from_values,
                            &reference,
                            &head_values,
                        )?;
                        self.record_pin_removals(*pr, &honoured_removals)?;
                        if let Some(reason) = &retired {
                            self.record_pin_retirement(*pr, reason)?;
                        }
                        accepted.insert(*pr, delta);
                        earlier.push((*pr, full, head_values, from));
                    }
                }
            }
            if !skips.is_empty() {
                let refused: Vec<i64> = skips.iter().map(|(pr, _)| *pr).collect();
                for (pr, reason) in &skips {
                    skipped.insert(*pr);
                    self.event("recount-skip", &format!("#{pr}: {reason}"));
                    lock(&self.report).recount_skips.push(RecountSkip {
                        pr: *pr,
                        reason: reason.clone(),
                    });
                }
                self.requeue(&refused, "recount-pins refused");
                if !self.simulating() {
                    let records: Vec<crate::decisions::SkipRecord> = skips
                        .iter()
                        .map(|(pr, reason)| crate::decisions::SkipRecord {
                            decision: "skip".to_owned(),
                            pr: *pr,
                            reason: reason.clone(),
                            run: lock(&self.report).run.clone(),
                            at: now(),
                        })
                        .collect();
                    if let Err(error) = crate::decisions::append_skips(&self.state.root, &records) {
                        self.event("decisions", &format!("skip log not written: {error}"));
                    }
                }
            }
        }
        for pr in prs {
            if skipped.contains(pr) {
                continue;
            }
            if deps
                .get(pr)
                .is_some_and(|befores| !befores.is_disjoint(&skipped))
            {
                skipped.insert(*pr);
                held.push(*pr);
                continue;
            }
            // A change recounted against an earlier change's head cannot land without it.
            if stacked_on.get(pr).is_some_and(|on| !kept.contains(on)) {
                skipped.insert(*pr);
                held.push(*pr);
                continue;
            }
            let item = &items[pr];
            if item.exact && !self.git.lands_exactly(&tip, &item.head)? {
                skipped.insert(*pr);
                conflicts.push((*pr, "not-fast-forward", short(&tip).to_owned()));
                continue;
            }
            let mut exclude: Vec<&str> = kept.iter().map(|p| items[p].head.as_str()).collect();
            exclude.extend(exclude_heads.iter().map(String::as_str));
            let carried: Vec<String> = exclude.iter().map(|head| (*head).to_owned()).collect();
            let message = format!("Merge #{pr} ({})", item.head_ref);
            // An exact change is its own candidate, unchanged: never replayed (a rebase drops a
            // merge's second parent) and never wrapped in a merge the queue made.
            let combined = if item.exact {
                Combined::Clean(item.head.clone())
            } else {
                self.git.combine_with(
                    self.config.combine,
                    &tip,
                    &item.head,
                    &exclude,
                    &message,
                    &|path| {
                        regen.covers(path)
                            || (recount && path == crate::recount::PIN_PATH)
                            || self.config.pin_site(path)
                    },
                )?
            };
            let (next, mut conflicted) = match combined {
                Combined::Clean(next) => (next, Vec::new()),
                Combined::NeedsRegen(next, paths) => (next, paths),
                Combined::Conflict(paths) => {
                    skipped.insert(*pr);
                    conflicts.push((*pr, "conflict", paths.join(", ")));
                    continue;
                }
            };
            // A pinned commit of another repository the change moves: the descendant of the
            // target's pin and the change's goes to every site (see `crate::pins`). Exact
            // changes keep their own commits and are never rewritten.
            let next = if self.config.pins.is_empty() || item.exact {
                next
            } else {
                match crate::pins::resolve(
                    &self.git,
                    &self.config.pins,
                    &tip,
                    &item.head,
                    &next,
                    &conflicted,
                    *pr,
                )? {
                    crate::pins::Outcome::Resolved(next, decided) => {
                        // Pinned files the combination settled are resolved now, not stale.
                        conflicted.retain(|path| !self.config.pin_site(path));
                        self.record_pin_resolutions(decided)?;
                        next
                    }
                    crate::pins::Outcome::Refused(kind, why) => {
                        skipped.insert(*pr);
                        conflicts.push((*pr, kind, why));
                        continue;
                    }
                }
            };
            // Recount this prefix first: base plus the deltas of the changes kept so far and
            // this one's. It runs before regeneration because generated files can embed the
            // pins, and a pin file whose conflict was settled on the target's side holds the
            // target's numbers until it is recounted. Exact changes keep their own commits and
            // are never rewritten. The running totals take this change's delta only once the
            // change is kept.
            let mut counted = applied.clone();
            let next = if recount && !item.exact {
                if let Some(delta) = accepted.get(pr) {
                    for (key, d) in delta {
                        *counted.entry(key.clone()).or_insert(0) += d;
                    }
                }
                let values: BTreeMap<(String, usize), u64> = counted
                    .iter()
                    .map(|(key, value)| (key.clone(), (*value).max(0) as u64))
                    .collect();
                self.recount_apply(&next, *pr, &values, base_text.as_deref())?
            } else {
                next
            };
            // A pin the change introduces must survive the combination: a pin-file conflict
            // settled on the target's side drops the change's lines in that hunk, its new entry
            // included, and recounting cannot rewrite an entry that is not there.
            if recount && !item.exact {
                if let Some(delta) = accepted.get(pr) {
                    let base_values = crate::recount::values(base_text.as_deref());
                    let combined = crate::recount::values(
                        self.git
                            .show_file(&next, crate::recount::PIN_PATH)?
                            .as_deref(),
                    );
                    if let Some((name, index)) = delta
                        .keys()
                        .find(|key| !base_values.contains_key(*key) && !combined.contains_key(*key))
                    {
                        skipped.insert(*pr);
                        conflicts.push((
                            *pr,
                            "conflict",
                            format!(
                                "{} (the pin {name:?} (occurrence {index}) it introduces was lost settling that file's conflict)",
                                crate::recount::PIN_PATH
                            ),
                        ));
                        continue;
                    }
                }
            }
            // Regenerate right after this change whenever the combined tree may hold stale
            // generated files: the change conflicted in one (settled on the target's side), its
            // combination changed one (a textual merge of generated files need not be the
            // generator's output), or `when = always`. Doing it per change keeps every prefix a
            // self-consistent tree for culprit probes, and the next change builds on the
            // regenerated prefix, so the prefixes form a fast-forward chain for per-change
            // landing drivers.
            let touched = regen.enabled()
                && (!conflicted.is_empty()
                    || regen.always()
                    || self
                        .git
                        .diff_files(&tip, &next)?
                        .iter()
                        .any(|path| regen.covers(path)));
            let next = if touched {
                let change = RegenChange {
                    parent: tip.clone(),
                    head: item.head.clone(),
                    base: self.change_base(&tip, &item.head, &carried)?,
                };
                match self.regenerate(&next, *pr, &conflicted, Some(&change))? {
                    // An exact change is never rewritten: regeneration must leave it as it is.
                    Ok(done) if item.exact && done != next => {
                        skipped.insert(*pr);
                        conflicts.push((
                            *pr,
                            "exact-regen",
                            format!("regeneration rewrites it (to {})", short(&done)),
                        ));
                        continue;
                    }
                    Ok(done) => done,
                    Err((kind, why)) => {
                        // Before blaming this change, check that the generator works on the
                        // tree just before it: if that fails too, the base or the generator's
                        // environment is broken, and every change would be ejected in turn.
                        if !generator_ok.contains(&tip) {
                            match self.regenerate(&tip, *pr, &[], None)? {
                                Ok(_) => {
                                    generator_ok.insert(tip.clone());
                                }
                                Err((_, parent_why)) => {
                                    return Err(format!(
                                        "regeneration fails on {} itself, before #{pr}: {parent_why}; fix the base or the generator (no change was ejected)",
                                        short(&tip)
                                    ));
                                }
                            }
                        }
                        // For an exact change the generator runs check-only — its
                        // output can never be adopted — so its failure is a failed
                        // check on the submitted tree, reported distinctly from a
                        // failed regeneration of a change that expected one.
                        let kind = if item.exact {
                            "regen-check-failed"
                        } else {
                            kind
                        };
                        skipped.insert(*pr);
                        conflicts.push((*pr, kind, why));
                        continue;
                    }
                }
            } else {
                next
            };
            applied = counted;
            tip = next;
            kept.push(*pr);
            prefixes.push(tip.clone());
        }
        self.requeue(&held, "a dependency did not combine");
        // Landing guard: a committed merge-conflict marker in the candidate
        // makes downstream files unparseable (a marked-up JSON DAG once
        // reached main through a landing that never parsed it). Refuse
        // before any validation runs.
        let markers = self.git.conflict_markers(parent, &tip)?;
        if !markers.is_empty() {
            return Err(format!(
                "candidate {} contains conflict marker(s); refusing to validate: {}",
                short(&tip),
                markers.join("; ")
            ));
        }
        // Intermediate commits land in history too: markers a later commit
        // resolves still break bisection at that commit.
        let history_markers = self.git.conflict_markers_in_range(parent, &tip)?;
        if !history_markers.is_empty() {
            return Err(format!(
                "candidate {} range contains conflict marker(s) in an intermediate commit; refusing to validate: {}",
                short(&tip),
                history_markers.join("; ")
            ));
        }
        {
            let mut carried = lock(&self.carried);
            let mut so_far = beneath;
            for (pr, prefix) in kept.iter().zip(&prefixes) {
                so_far.push(*pr);
                carried.insert(prefix.clone(), so_far.clone());
            }
        }
        Ok((
            Candidate {
                prs: kept,
                parent: parent.to_owned(),
                base: parent.to_owned(),
                tip,
                prefixes,
            },
            conflicts,
        ))
    }

    /// The commit change `head`'s own edits start from, as combined onto `parent`: the head of
    /// the nearest change in `carried` (landed, carried by a batch beneath, or earlier in this
    /// batch) that `head` is stacked on, or else the merge base of `parent` and `head` (empty for
    /// unrelated histories).
    fn change_base(&self, parent: &str, head: &str, carried: &[String]) -> Result<String, String> {
        let merge_base = self.git.merge_base(parent, head).unwrap_or_default();
        let added: BTreeSet<String> = self
            .git
            .run(&["rev-list", &format!("{parent}..{head}")])?
            .lines()
            .map(str::to_owned)
            .collect();
        let under: Vec<&String> = carried.iter().filter(|h| added.contains(*h)).collect();
        let mut nearest: Vec<&String> = Vec::new();
        for candidate in &under {
            let mut covered = false;
            for other in &under {
                if other != candidate && self.git.is_ancestor(candidate, other)? {
                    covered = true;
                    break;
                }
            }
            if !covered && !nearest.contains(candidate) {
                nearest.push(candidate);
            }
        }
        Ok(match nearest.as_slice() {
            [one] => (*one).clone(),
            _ => merge_base,
        })
    }

    /// Rewrite the generated files on `tip` (which just combined `pr`) with the configured
    /// command and commit the result. `Ok(Err((kind, why)))` means this change cannot be
    /// regenerated: `regen-build-failed` (the optional build step failed: the combined tree
    /// cannot build the generator), `regen-failed` (the generator command failed), `conflict`
    /// (it failed reporting a real conflict), `regen-touched-other` or `regen-left-conflict`.
    /// `Err` (including a failure to start a process) means the run itself cannot continue.
    /// `change` is the change `tip` combined onto its parent; `None` when `tip` holds no change
    /// of its own, as when checking the generator on the tree before a change.
    #[allow(clippy::type_complexity)]
    fn regenerate(
        &self,
        tip: &str,
        pr: i64,
        conflicted: &[String],
        change: Option<&RegenChange>,
    ) -> Result<Result<String, (&'static str, String)>, String> {
        let regen = &self.config.regenerate;
        let (parent, head, base) = match change {
            Some(change) => (
                change.parent.as_str(),
                change.head.as_str(),
                change.base.as_str(),
            ),
            None => ("", "", ""),
        };
        if !regen.enabled() {
            return Ok(Err((
                "regen-failed",
                "generated files conflict but no regeneration is configured".into(),
            )));
        }
        let slot = self.slots.take();
        let result = (|| -> Result<Result<String, (&'static str, String)>, String> {
            let checkout = self.slots.checkout(slot, tip)?;
            // A generator killed by an outside signal (a service stop, the OOM killer) says
            // nothing about the change: stop the run instead of ejecting it.
            let run_script = |script: &str, what: &str| -> Result<std::process::Output, String> {
                let output = Command::new("sh")
                    .arg("-c")
                    .arg(script)
                    .current_dir(&checkout)
                    .env("MQ_PR", pr.to_string())
                    .env("MQ_REGEN_PATHS", regen.paths.join(" "))
                    .env("MQ_CONFLICTED", conflicted.join(" "))
                    .env("MQ_HEAD", head)
                    .env("MQ_PARENT", parent)
                    .env("MQ_CHANGE_BASE", base)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|error| format!("cannot run {what}: {error}"))?;
                if let Some(signal) = crate::interrupt::outside_kill(&output.status) {
                    return Err(crate::interrupt::killed(what, signal));
                }
                if !output.status.success() {
                    crate::interrupt::check(&format!("reading the {what} failure"))?;
                }
                Ok(output)
            };
            if !regen.build_command.trim().is_empty() {
                let built = run_script(&regen.build_command, "regenerate.build_command")?;
                if !built.status.success() {
                    return Ok(Err((
                        "regen-build-failed",
                        format!(
                            "build exited {}: {}",
                            built.status.code().unwrap_or(-1),
                            output_tail(&built, 6)
                        ),
                    )));
                }
            }
            let output = run_script(&regen.command, "regenerate.command")?;
            if !output.status.success() {
                // The command found a real conflict (in a partly hand-written generated file):
                // the change needs a rebase, and nothing is wrong with the generator.
                let conflicts = prefixed_lines(&output.stdout, "merge-queue-conflict:");
                if !conflicts.is_empty() {
                    return Ok(Err(("conflict", conflicts.join("; "))));
                }
                return Ok(Err((
                    "regen-failed",
                    format!(
                        "regenerate.command failed (exit {}): {}",
                        output.status.code().unwrap_or(-1),
                        output_tail(&output, 6)
                    ),
                )));
            }
            let mut wt = Git::new(&checkout);
            wt.identity = self.git.identity.clone();
            let mut changed: Vec<String> = wt
                .run(&["diff", "--name-only", "--no-renames", "HEAD"])?
                .lines()
                .chain(
                    wt.run(&["ls-files", "--others", "--exclude-standard"])?
                        .lines(),
                )
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
            changed.sort();
            changed.dedup();
            let stray: Vec<&String> = changed.iter().filter(|path| !regen.covers(path)).collect();
            if !stray.is_empty() {
                return Ok(Err((
                    "regen-touched-other",
                    format!(
                        "regenerate.command changed files that are not generated: {}",
                        stray
                            .iter()
                            .map(|p| p.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )));
            }
            for path in conflicted.iter().chain(&changed) {
                let text = std::fs::read_to_string(checkout.join(path)).unwrap_or_default();
                if text
                    .lines()
                    .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> "))
                {
                    return Ok(Err((
                        "regen-left-conflict",
                        format!("conflict markers remain in {path} after regeneration"),
                    )));
                }
            }
            let commit = if changed.is_empty() {
                tip.to_owned()
            } else {
                let mut add = vec!["add", "-A", "--"];
                add.extend(changed.iter().map(String::as_str));
                wt.run(&add)?;
                // The message names every regenerated path, so it grows
                // without bound; feed it on stdin (`-F -`), never as an
                // argument, which Linux caps at 131,072 bytes per string.
                let message = format!("merge-queue: regenerate {} after #{pr}", changed.join(", "));
                let mut command = Command::new("git");
                command
                    .arg("-C")
                    .arg(&checkout)
                    .args(["commit", "-q", "--no-verify", "-F", "-"]);
                if let Some((name, email)) = &self.git.identity {
                    command
                        .env("GIT_AUTHOR_NAME", name)
                        .env("GIT_AUTHOR_EMAIL", email)
                        .env("GIT_COMMITTER_NAME", name)
                        .env("GIT_COMMITTER_EMAIL", email);
                }
                command
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                let mut child = command
                    .spawn()
                    .map_err(|error| format!("cannot commit regenerated files: {error}"))?;
                {
                    use std::io::Write;
                    let mut stdin = child
                        .stdin
                        .take()
                        .ok_or_else(|| "cannot commit regenerated files: no stdin".to_owned())?;
                    stdin
                        .write_all(message.as_bytes())
                        .map_err(|error| format!("cannot commit regenerated files: {error}"))?;
                }
                let committed = child
                    .wait_with_output()
                    .map_err(|error| format!("cannot commit regenerated files: {error}"))?;
                if !committed.status.success() {
                    return Err(format!(
                        "cannot commit regenerated files: {}",
                        String::from_utf8_lossy(&committed.stderr).trim()
                    ));
                }
                wt.rev_parse("HEAD")?
            };
            let notes = prefixed_lines(&output.stdout, "merge-queue-note:");
            if !conflicted.is_empty() {
                self.event(
                    "regenerated-conflict",
                    &format!(
                        "#{pr}: conflict only in generated paths ({}); settled on the target's side and regenerated at {}",
                        conflicted.join(", "),
                        short(&commit)
                    ),
                );
            }
            self.event(
                "regenerate",
                &format!(
                    "#{pr}: {} at {}{}{}",
                    if changed.is_empty() {
                        "generated files already current".to_owned()
                    } else {
                        format!("rewrote {}", changed.join(", "))
                    },
                    short(&commit),
                    if conflicted.is_empty() {
                        String::new()
                    } else {
                        format!(" (conflicted: {})", conflicted.join(", "))
                    },
                    if notes.is_empty() {
                        String::new()
                    } else {
                        format!("; {}", notes.join("; "))
                    }
                ),
            );
            self.record_regenerate_notes(pr, &notes)?;
            lock(&self.report).regenerated.push(Regeneration {
                pr,
                conflicted: conflicted.to_vec(),
                rewritten: changed,
                commit: commit.clone(),
                notes,
            });
            Ok(Ok(commit))
        })();
        self.slots.give(slot);
        result
    }

    /// Record what a regeneration after change `pr` said it did in the change's history, once
    /// per run (a batch rebuilt during a culprit search regenerates the same change again).
    fn record_regenerate_notes(&self, pr: i64, notes: &[String]) -> Result<(), String> {
        if notes.is_empty() || self.simulating() {
            return Ok(());
        }
        let seen: Vec<String> = lock(&self.report)
            .regenerated
            .iter()
            .filter(|regeneration| regeneration.pr == pr)
            .flat_map(|regeneration| regeneration.notes.clone())
            .collect();
        let mut items = lock(&self.items);
        if let Some(item) = items.get_mut(&pr) {
            for note in notes.iter().filter(|note| !seen.contains(note)) {
                item.log("regenerate-note", note.clone());
            }
            self.state.save_item(item)?;
        }
        Ok(())
    }

    /// Record pin resolutions in the run report, the run's events and each change's history,
    /// once per run (a batch rebuilt during a culprit search resolves the same pins again).
    fn record_pin_resolutions(&self, decided: Vec<crate::pins::Resolution>) -> Result<(), String> {
        for resolution in decided {
            if lock(&self.report).pin_resolutions.contains(&resolution) {
                continue;
            }
            let detail = resolution.describe();
            self.event("pin-resolved", &detail);
            if !self.simulating() {
                let mut items = lock(&self.items);
                if let Some(item) = items.get_mut(&resolution.pr) {
                    item.log("pin-resolved", detail);
                    self.state.save_item(item)?;
                }
            }
            lock(&self.report).pin_resolutions.push(resolution);
        }
        Ok(())
    }

    /// Record the pin decreases change `pr` declared and its batch accepted: in the run report,
    /// the run's events and the change's history.
    fn record_pin_decreases(
        &self,
        pr: i64,
        honoured: &[crate::recount::Decrease],
        mb_values: &BTreeMap<(String, usize), u64>,
        reference: &str,
        head_values: &BTreeMap<(String, usize), u64>,
    ) -> Result<(), String> {
        for decrease in honoured {
            let key = (decrease.name.clone(), decrease.occurrence);
            let shown = |values: &BTreeMap<(String, usize), u64>| {
                values
                    .get(&key)
                    .map_or_else(|| "absent".to_owned(), u64::to_string)
            };
            let detail = format!(
                "declared decrease of pin {:?} (occurrence {}) by {} accepted ({} at {reference}, {} at the head): {}",
                decrease.name,
                decrease.occurrence,
                decrease.amount,
                shown(mb_values),
                shown(head_values),
                decrease.reason
            );
            self.event("count-pin-decrease", &format!("#{pr}: {detail}"));
            lock(&self.report).pin_decreases.push(PinDecrease {
                pr,
                pin: decrease.name.clone(),
                occurrence: decrease.occurrence,
                amount: decrease.amount,
                reason: decrease.reason.clone(),
            });
            if !self.simulating() {
                let mut items = lock(&self.items);
                if let Some(item) = items.get_mut(&pr) {
                    item.log("count-pin-decrease", detail);
                    self.state.save_item(item)?;
                }
            }
        }
        Ok(())
    }

    /// Record the pin removals change `pr` declared and its batch accepted: in the run
    /// report, the run's events and the change's history.
    fn record_pin_removals(
        &self,
        pr: i64,
        honoured: &[crate::recount::HonouredRemoval],
    ) -> Result<(), String> {
        for removal in honoured {
            let detail = format!(
                "declared removal of pin(s) matching {:?} ({} entries) accepted: {}",
                removal.declaration.pattern, removal.removed, removal.declaration.reason
            );
            self.event("count-pin-removed", &format!("#{pr}: {detail}"));
            lock(&self.report).pin_removals.push(PinRemoval {
                pr,
                pattern: removal.declaration.pattern.clone(),
                removed: removal.removed,
                reason: removal.declaration.reason.clone(),
            });
            if !self.simulating() {
                let mut items = lock(&self.items);
                if let Some(item) = items.get_mut(&pr) {
                    item.log("count-pin-removed", detail);
                    self.state.save_item(item)?;
                }
            }
        }
        Ok(())
    }

    /// Record the pin-table retirement change `pr` declared and its batch
    /// accepted: in the run report, the run's events and the change's history.
    fn record_pin_retirement(&self, pr: i64, reason: &str) -> Result<(), String> {
        let detail = format!("declared retirement of the pin table accepted: {reason}");
        self.event("count-pins-retired", &format!("#{pr}: {detail}"));
        lock(&self.report).pin_retirements.push(PinRetirement {
            pr,
            reason: reason.to_owned(),
        });
        if !self.simulating() {
            let mut items = lock(&self.items);
            if let Some(item) = items.get_mut(&pr) {
                item.log("count-pins-retired", detail);
                self.state.save_item(item)?;
            }
        }
        Ok(())
    }

    /// Rewrite the pin counts on `tip` to `values` and commit the result;
    /// returns `tip` unchanged when the counts already match (or there is
    /// no pin file to rewrite). Only the numbers change.
    fn recount_apply(
        &self,
        tip: &str,
        pr: i64,
        values: &BTreeMap<(String, usize), u64>,
        base_text: Option<&str>,
    ) -> Result<String, String> {
        if values.is_empty() {
            return Ok(tip.to_owned());
        }
        let slot = self.slots.take();
        let result = (|| -> Result<String, String> {
            let checkout = self.slots.checkout(slot, tip)?;
            let path = checkout.join(crate::recount::PIN_PATH);
            let Ok(text) = std::fs::read_to_string(&path) else {
                return Ok(tip.to_owned());
            };
            // A still-conflicted file has no single comment set; the base
            // text is the template and only the numbers move.
            let rewritten = if crate::recount::has_conflict_markers(&text) {
                match base_text {
                    Some(base) => crate::recount::rewrite_pins(base, values),
                    None => return Ok(tip.to_owned()),
                }
            } else {
                crate::recount::rewrite_pins(&text, values)
            };
            if rewritten == text {
                return Ok(tip.to_owned());
            }
            std::fs::write(&path, &rewritten)
                .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            let mut wt = Git::new(&checkout);
            wt.identity = self.git.identity.clone();
            wt.run(&["add", "--", crate::recount::PIN_PATH])?;
            let message = format!("merge-queue: recount pins after #{pr}");
            let mut command = Command::new("git");
            command
                .arg("-C")
                .arg(&checkout)
                .args(["commit", "-q", "--no-verify", "-m", &message]);
            if let Some((name, email)) = &self.git.identity {
                command
                    .env("GIT_AUTHOR_NAME", name)
                    .env("GIT_AUTHOR_EMAIL", email)
                    .env("GIT_COMMITTER_NAME", name)
                    .env("GIT_COMMITTER_EMAIL", email);
            }
            let committed = command
                .output()
                .map_err(|error| format!("cannot commit recounted pins: {error}"))?;
            if !committed.status.success() {
                return Err(format!(
                    "cannot commit recounted pins: {}",
                    String::from_utf8_lossy(&committed.stderr).trim()
                ));
            }
            let commit = wt.rev_parse("HEAD")?;
            self.event(
                "recount",
                &format!(
                    "#{pr}: recounted {} at {}",
                    crate::recount::PIN_PATH,
                    short(&commit)
                ),
            );
            Ok(commit)
        })();
        self.slots.give(slot);
        result
    }

    /// The commit for prefix `i` of `candidate` with generated files refreshed,
    /// regenerating that specific prefix on first use and caching the result on
    /// the candidate so each prefix is regenerated at most once.
    ///
    /// Prefix decision: stale prefixes are not accepted. Validation selection
    /// can depend on generated paths: `shared_select` in `validate.rs` runs the
    /// configured `validator.select` shell command inside a checkout of the
    /// prefix commit with `MQ_BASE`/`MQ_HEAD` set, so a select script may map
    /// generated files to tests; `Runner::finish_red` uses exactly that to
    /// compute the tests a culprit affected. Probe validation can depend on
    /// them too: `find_culprit` runs the validator in a prefix checkout, and a
    /// test may compare a generated file against its sources (the `gen` test in
    /// `tests/cli_regen.rs` does). A stale generated file could therefore
    /// change a selection or a probe verdict and blame the wrong change, so the
    /// specific prefix is regenerated when probed. Prefix `0` is the parent,
    /// which was itself validated before landing, and the final prefix is the
    /// already-regenerated tip; neither is regenerated here. When the batch
    /// never touched a generated file (or regeneration is unconfigured) the
    /// raw prefix is returned unchanged.
    fn regenerated_prefix(&self, candidate: &Candidate, i: usize) -> Result<String, String> {
        Ok(candidate.prefix(i).to_owned())
    }

    /// Whether green results recorded at exactly `commit` in this run cover `selection`; see
    /// [`covered_by`].
    fn covered(&self, commit: &str, selection: &Selection) -> bool {
        covered_by(&lock(&self.report).validations, commit, selection)
    }

    /// Base evidence for a culprit search on `candidate`: whether the base
    /// (prefix 0) is a validated queue landing, and whether a recorded green
    /// at the base tree already covers `focus`. A landing is a tip this run
    /// landed, a focused landing still owed a complete run (persisted
    /// across runs), or a landing an earlier run recorded on a persisted
    /// item (#1378 mq-trust-base-across-runs: every focused landing also
    /// records an obligation, so a landed record is a complete landing
    /// or one whose obligation has since been discharged); anything else
    /// reached the branch outside the queue.
    fn base_evidence(&self, candidate: &Candidate, focus: &Selection) -> BaseEvidence {
        let queue_landing = lock(&self.report)
            .landed
            .iter()
            .any(|landed| landed.tip == candidate.parent)
            || self
                .state
                .obligations()
                .map(|all| all.iter().any(|o| o.landed == candidate.parent))
                .unwrap_or(false)
            || self
                .state
                .items()
                .map(|items| persisted_queue_landing(&items, &candidate.parent))
                .unwrap_or(false);
        BaseEvidence {
            queue_landing,
            recorded_green: self.covered(&candidate.parent, focus),
        }
    }

    /// Record a red batch on its base; the shared failures when a disjoint
    /// batch already failed the same test on the same base (base suspect).
    fn note_base_failure(
        &self,
        candidate: &Candidate,
        failed: &BTreeSet<TestId>,
    ) -> Option<BTreeSet<TestId>> {
        let mut sightings = lock(&self.base_sightings);
        let shared = disjoint_shared_failure(&sightings, &candidate.parent, &candidate.prs, failed);
        sightings.push(BaseSighting {
            parent: candidate.parent.clone(),
            prs: candidate.prs.clone(),
            failed: failed.clone(),
        });
        if shared.is_empty() {
            None
        } else {
            Some(shared)
        }
    }

    /// Whether a disjoint batch already failed a shared test on this base.
    fn base_suspect_shared(
        &self,
        candidate: &Candidate,
        failed: &BTreeSet<TestId>,
    ) -> Option<BTreeSet<TestId>> {
        let sightings = lock(&self.base_sightings);
        let shared = disjoint_shared_failure(&sightings, &candidate.parent, &candidate.prs, failed);
        if shared.is_empty() {
            None
        } else {
            Some(shared)
        }
    }

    /// Build, then eject whatever did not combine (and set its dependents aside).
    fn build_and_eject(
        &self,
        parent: &str,
        prs: &[i64],
        pending: &mut VecDeque<Vec<i64>>,
        context: &str,
    ) -> Result<Candidate, String> {
        let prs = self.prechecked(prs, pending)?;
        let (candidate, rejected) = self.build(parent, &prs)?;
        // Built on a batch still in flight, not on the base, a change may fail to combine
        // because of a change that never lands: it is set aside, not ejected.
        let in_flight = parent != lock(&self.base).as_str();
        for (pr, kind, detail) in rejected {
            if in_flight {
                self.set_aside(pr, kind, &detail, parent, pending)?;
                continue;
            }
            let reason = match kind {
                "conflict" => format!(
                    "does not combine onto {}{context}: conflicts on {detail}; rebase and resubmit",
                    short(parent)
                ),
                "pin" => format!(
                    "cannot combine onto {}{context}: {detail}; update the change's pin and resubmit",
                    short(parent)
                ),
                "not-fast-forward" => format!(
                    "must land exactly as submitted (an exact change: submitted --exact, or another repository requires its exact head), but it is not on top of {detail}{context}: neither linear on it nor a merge whose first parent is it; rebuild it on {detail}, revalidate, and resubmit (and update anything that requires it)"
                ),
                "exact-regen" => format!(
                    "must land exactly as submitted (an exact change), but onto {}{context} {detail}; regenerate in the change itself and resubmit",
                    short(parent)
                ),
                "regen-check-failed" => format!(
                    "must land exactly as submitted (an exact change), but the generator's check onto {}{context} failed: {detail}; fix the generated files in the change itself and resubmit",
                    short(parent)
                ),
                "regen-build-failed" => format!(
                    "the combined tree onto {}{context} does not build the generator, so its generated files cannot be regenerated (the change is stale against the base or breaks the generator's sources): {detail}",
                    short(parent)
                ),
                "regen-touched-other" | "regen-left-conflict" => format!(
                    "regeneration onto {}{context} is unsafe: {detail}",
                    short(parent)
                ),
                _ => format!(
                    "the generator failed onto {}{context}: {detail}",
                    short(parent)
                ),
            };
            self.eject(pr, kind, &reason, &[])?;
            self.drop_dependents(pr, pending);
        }
        Ok(candidate)
    }

    /// `prs` without the changes whose head fails the precheck, each ejected (with the changes
    /// that depend on it) before any batch is built on it. A head checked at submission answers
    /// from its kept verdict at once; this catches a change queued before the precheck was
    /// configured, or whose verdict has expired.
    fn prechecked(
        &self,
        prs: &[i64],
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<Vec<i64>, String> {
        let precheck = &self.config.precheck;
        if self.simulating()
            || (precheck.command.trim().is_empty() && precheck.background.trim().is_empty())
        {
            return Ok(prs.to_vec());
        }
        let base = lock(&self.base).clone();
        let mut kept = Vec::new();
        for &pr in prs {
            let item = lock(&self.items).get(&pr).cloned();
            // The quick check is run here if it has no verdict yet. The slow one only counts if
            // the background worker has kept its verdict by now: a change not checked yet joins
            // the batch, and the worker is asked to check it.
            let verdict = item.as_ref().and_then(|item| {
                crate::precheck::check(
                    &self.state.root,
                    &self.config,
                    &self.git,
                    pr,
                    &item.head_ref,
                    &item.head,
                    &base,
                )
                .filter(|verdict| verdict.outcome == crate::precheck::Outcome::Failed)
                .or_else(|| {
                    crate::precheck::background(
                        &self.state.root,
                        &self.config,
                        &self.git,
                        pr,
                        &item.head_ref,
                        &item.head,
                        &base,
                    )
                })
            });
            match verdict {
                Some(verdict) if verdict.outcome == crate::precheck::Outcome::Failed => {
                    let path = crate::precheck::verdict_path(
                        &self.state.root,
                        &verdict.head,
                        &verdict.command,
                    );
                    self.eject(pr, "precheck", &verdict.refusal(pr, &path), &[])?;
                    self.drop_dependents(pr, pending);
                }
                _ => kept.push(pr),
            }
        }
        Ok(kept)
    }

    /// A change that does not combine onto `parent`, the candidate of a batch still in flight:
    /// what it fails on may be a change that never lands, so it is set aside for the rest of the
    /// run instead of ejected, with the changes that depend on it. The next run plans it on the
    /// base, where it is ejected only if it still does not combine.
    fn set_aside(
        &self,
        pr: i64,
        kind: &str,
        detail: &str,
        parent: &str,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<(), String> {
        let why = format!(
            "set aside: does not combine onto {}, the candidate of a batch still in flight \
             ({kind}: {detail}); the next run plans it on the base, and ejects it only if it \
             still does not combine there",
            short(parent)
        );
        if !self.simulating() {
            let mut items = lock(&self.items);
            if let Some(item) = items.get_mut(&pr) {
                item.log("set-aside", why.clone());
                self.state.save_item(item)?;
            }
        }
        self.requeue(&[pr], &why);
        self.drop_dependents_because(pr, pending, &format!("depend on #{pr}, set aside"));
        Ok(())
    }

    /// Run validations concurrently and wait for all of them.
    fn validate_all(&self, jobs: Vec<Job>) -> Vec<JobResult> {
        let never = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .into_iter()
                .map(|job| {
                    let never = &never;
                    scope.spawn(move || self.validate_one(job, never))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("validation thread panicked".to_owned()))
                })
                .collect()
        })
    }

    fn validate_one(&self, job: Job, cancel: &AtomicBool) -> JobResult {
        crate::interrupt::check(&format!("validating {}", list(&job.prs)))?;
        if self.draining() {
            return Err(format!(
                "{}: not starting the {} validation of {}; the changes stay queued",
                crate::drain::DRAINED,
                job.purpose,
                list(&job.prs)
            ));
        }
        let id = {
            let mut next = lock(&self.next_validation);
            *next += 1;
            *next
        };
        let dir = self
            .run_dir
            .join("validations")
            .join(format!("{id:04}-{}", job.purpose));
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        self.event(
            "validate",
            &format!(
                "v{id} {} {} on {}: {}{} ({})",
                job.purpose,
                list(&job.prs),
                short(&job.commit),
                job.selection.summary(),
                if job.extra.is_empty() {
                    String::new()
                } else {
                    format!(" + {}", ids(&job.extra.iter().cloned().collect::<Vec<_>>()))
                },
                job.policy
            ),
        );
        // A probe rerunning an earlier red run's failures at the same commit gets that run's
        // handle, so a runner that can rerun only the failed parts can do so. Nothing else at
        // that commit is a rerun (see `RerunHandle::serves`). Only with same-commit
        // confirmation on: off, the queue asks for no rerun.
        let mut extra: Vec<(String, String)> = lock(&self.handles)
            .get(&job.commit)
            .filter(|previous| self.config.validator.confirm_reruns && previous.serves(&job))
            .map(|previous| {
                vec![
                    ("MQ_RERUN_FROM".to_owned(), previous.handle.clone()),
                    ("MQ_RERUN_OF".to_owned(), previous.dir.display().to_string()),
                ]
            })
            .unwrap_or_default();
        // The validator is told what its candidate was built on, so a queue-mode
        // runner can diff against the job's own base (see MQ_PARENT, crate::validate).
        extra.push((crate::validate::BASE_ENV.to_owned(), job.base.clone()));
        extra.push((crate::validate::PARENT_ENV.to_owned(), job.parent.clone()));
        // The validator is told the job's purpose (#1377), finer for
        // culprit probes than the record's purpose (see `mq_purpose`).
        extra.push((
            crate::validate::PURPOSE_ENV.to_owned(),
            job.mq_purpose.to_owned(),
        ));
        // A candidate validation may stop at its first red step (`validator.fail_fast`). The
        // complete run on the base (`widen`) never does: its record names every failure.
        if self.config.validator.fail_fast && job.purpose != "widen" {
            extra.push((crate::validate::FAIL_FAST_ENV.to_owned(), "1".to_owned()));
        }
        if job.peripheral {
            extra.push((crate::validate::PERIPHERAL_ENV.to_owned(), "1".to_owned()));
        }
        if !job.extra.is_empty() {
            extra.push((
                crate::validate::EXTRA_TESTS_ENV.to_owned(),
                job.extra
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
            ));
        }
        let start_ms = self.started.elapsed().as_millis() as u64;
        let ran = match &self.donors {
            Some(donors) if donors.mode == crate::state::Offload::Decide => {
                self.donor_validate(donors, id, &job, &dir, cancel)?
            }
            _ => {
                // Compare mode: donors validate the same commit too, but only the local
                // verdict decides; a donor that cannot publish never affects it.
                let compared = self
                    .donors
                    .as_ref()
                    .filter(|donors| self.compares(donors, &job))
                    .and_then(|donors| {
                        self.publish(donors, &job)
                            .map_err(|error| {
                                self.event(
                                    "donor",
                                    &format!("v{id}: not published for comparison: {error}"),
                                )
                            })
                            .ok()
                            .map(|published| (donors, published))
                    });
                let slot = self.slots.take();
                let result = self.slots.checkout(slot, &job.commit).and_then(|checkout| {
                    self.validator
                        .run_with(&checkout, &job.selection, &dir, cancel, &extra)
                });
                self.slots.give(slot);
                if let Some((donors, published)) = compared {
                    let recorded = match &result {
                        // A local validation that never ran leaves nothing to compare, and
                        // the donor would spend a full validation on it.
                        Ok(ran) if ran.refused() => donors.store.cancel(
                            &published,
                            "the local validation could not run, so there is nothing to compare",
                        ),
                        Ok(ran) if !ran.cancelled && ran.interrupted.is_none() => {
                            donors.store.record_local(&published, local_verdict(ran))
                        }
                        _ => donors
                            .store
                            .cancel(&published, "the local validation did not finish"),
                    };
                    if let Err(error) = recorded {
                        self.event("donor", &format!("v{id}: comparison not recorded: {error}"));
                    }
                }
                result?
            }
        };
        // A test asked for beyond the suite that the runner never reported is missing, so a
        // runner that ignores the request is never green.
        let mut ran = ran;
        if !ran.cancelled && !ran.early_red && ran.interrupted.is_none() && !ran.refused() {
            ran.results
                .require(&Selection::of(job.extra.iter().cloned()));
        }
        if let Some(handle) = RerunHandle::of(&job.selection, &ran, &dir) {
            lock(&self.handles).insert(job.commit.clone(), handle);
        }
        let failed: Vec<TestId> = if ran.cancelled {
            Vec::new()
        } else {
            ran.failed().into_iter().collect()
        };
        // A class with evidence reads it from this validation's own log.
        let log_text = (!failed.is_empty()
            && crate::state::classify_reads_log(&self.config.classify))
        .then(|| read_lossy(&ran.log))
        .flatten();
        let classes = crate::state::classify(&self.config.classify, &failed, log_text.as_deref());
        let record = ValidationRecord {
            id,
            purpose: job.purpose.to_owned(),
            prs: job.prs,
            commit: job.commit,
            selection: ran.effective_selection.clone().unwrap_or(job.selection),
            policy: job.policy,
            extra: job.extra,
            results: ran.results.clone(),
            exit: ran.exit,
            log: ran.log.clone(),
            refused: ran.refused(),
            cancelled: ran.cancelled,
            classes,
            start_ms,
            elapsed_ms: ran.elapsed.as_millis() as u64,
            dir: dir.clone(),
            parent: job.parent,
            speculation: job.speculation,
            cpu_ms: ran.cpu.map(|cpu| cpu.as_millis() as u64),
            donor: ran.donor.clone(),
            early_red: ran.early_red,
        };
        write_json(&dir.join("record.json"), &record)?;
        self.event(
            "result",
            &format!(
                "v{id} {} in {:.1}s{}{}{}",
                if ran.interrupted.is_some() {
                    "interrupted"
                } else if record.cancelled {
                    "cancelled"
                } else if record.refused {
                    "refused"
                } else if record.green() {
                    "green"
                } else {
                    "red"
                },
                ran.elapsed.as_secs_f64(),
                if record.results.unattributed {
                    " (unattributed)"
                } else {
                    ""
                },
                if record.failed().is_empty() {
                    String::new()
                } else {
                    format!(", failed: {}", ids(&record.failed()))
                },
                if !record.early_red {
                    ""
                } else if ran.deterministic_red() {
                    " (early red: stopped at the first deterministic failure)"
                } else {
                    " (early red: stopped at the runner's early verdict)"
                }
            ),
        );
        {
            let mut report = lock(&self.report);
            report.validation_s += ran.elapsed.as_secs_f64();
            report.validations.push(record);
        }
        // An interrupted validation is recorded (cancelled) but is no result at all: every
        // caller propagates the error, so it can never become a landing or a culprit search.
        if let Some(why) = &ran.interrupted {
            return Err(format!("v{id}: {why}"));
        }
        Ok((id, ran))
    }

    /// Publish `job` for donors; returns the donor job id.
    fn publish(&self, donors: &Donors, job: &Job) -> Result<String, String> {
        let tree = self.git.tree_of(&job.commit)?;
        // The donor job records the batch's own planned base, so the
        // donor's validator and selection are measured against it
        // exactly as the local validation is (#1111).
        let base = &job.base;
        // Claim order (#1008): the job records whether any of its changes is
        // prioritized, and its batch's plan index, so a claim leases in plan
        // order instead of publication order. A speculative prefix flight
        // of a multi-change batch claims under that batch's index (#1196
        // front-starve); remainders and prefix probes keep age order.
        let (prioritized, plan_index) = {
            let report = lock(&self.report);
            let plan = &report.plan;
            let claim_order = lock(&self.claim_order).clone();
            let plan_index = if claim_order.is_empty() {
                plan_index_for(
                    &plan
                        .batches
                        .iter()
                        .map(|batch| batch.prs.clone())
                        .collect::<Vec<_>>(),
                    job,
                )
            } else {
                plan_index_for(&claim_order, job)
            };
            let prioritized = job.prs.iter().any(|pr| {
                plan.items
                    .iter()
                    .find(|item| item.pr == *pr)
                    .is_some_and(|item| item.prioritized)
            });
            (prioritized, plan_index)
        };
        let published = donors.store.publish(
            &job.commit,
            &tree,
            base,
            &job.parent,
            &job.selection,
            &job.extra,
            &lock(&self.publish_validator).clone(),
            &lock(&donors.tool).clone(),
            job.rooted,
            prioritized,
            plan_index,
            job.mq_purpose,
        )?;
        lock(&donors.published).push((published.id.clone(), job.commit.clone()));
        Ok(published.id)
    }

    /// Whether compare mode publishes `job` for donors too: only a new candidate (a batch or
    /// a remainder), and only once per commit in a run. A culprit probe or a flaky check
    /// repeats a candidate already published (a flaky check reruns the very same commit), and
    /// widening revalidates a landed one; each would cost a donor a full validation that
    /// compares nothing new.
    fn compares(&self, donors: &Donors, job: &Job) -> bool {
        matches!(job.purpose, "batch" | "remainder")
            && !lock(&donors.published)
                .iter()
                .any(|(_, commit)| *commit == job.commit)
    }

    /// Cancel this run's donor jobs the queue no longer wants. A job whose candidate is now in
    /// the base landed; once the run has `ended`, every job still live was superseded (the
    /// next run plans and publishes its candidates afresh). The donor of a cancelled job stops
    /// on its next renewal, and its receipt is refused.
    fn prune_donor_jobs(&self, ended: bool) {
        let Some(donors) = &self.donors else {
            return;
        };
        let base = lock(&self.base).clone();
        let mut published = lock(&donors.published);
        published.retain(|(id, commit)| {
            let landed = !base.is_empty()
                && (*commit == base || self.git.is_ancestor(commit, &base).unwrap_or(false));
            // A candidate that does not contain the current base can never land as
            // published: cancel it now instead of letting donors re-lease it into
            // stale-base refusals.
            let stale =
                !base.is_empty() && !landed && !self.git.is_ancestor(&base, commit).unwrap_or(true);
            // A kept stale root is still wanted while the run lives: its
            // verdict decides the batch, so a base move alone never retires
            // it here (the claim-time sweep honours the same rule). Once the
            // run has ended it is superseded like anything else.
            if stale && !ended && self.config.keep_stale_roots {
                if let Ok(record) = donors.store.get(id) {
                    if record.rooted && record.stale_protected() {
                        return true;
                    }
                }
            }
            let reason = if landed {
                crate::donor::CANDIDATE_LANDED.to_owned()
            } else if stale {
                format!(
                    "stale: the base moved to {}, which its candidate does not contain",
                    short(&base)
                )
            } else if ended {
                "superseded: the run that published it ended without landing its candidate"
                    .to_owned()
            } else {
                return true;
            };
            // In compare mode the receipt for a landed candidate can still be compared (it
            // cannot affect landing), so a leased job is kept for its donor. A candidate that
            // did not land (ejected, or left to the next run) is not worth a donor's time.
            // A stale candidate's receipt compares nothing, so it is cancelled either way.
            let retired = if donors.mode == crate::state::Offload::Compare && landed {
                donors.store.retire(id, &reason)
            } else {
                donors.store.cancel_live(id, &reason)
            };
            match retired {
                Ok(true) => self.event("donor", &format!("job {id} retired: {reason}")),
                Ok(false) => {}
                Err(error) => self.event("donor", &format!("cannot cancel job {id}: {error}")),
            }
            false
        });
    }

    /// Validate `job` on donors only (offload `decide`): publish, wait for an accepted
    /// receipt, and read it as this validation's result. A discarded candidate or a stop
    /// cancels the donor job.
    fn donor_validate(
        &self,
        donors: &Donors,
        id: usize,
        job: &Job,
        dir: &std::path::Path,
        cancel: &AtomicBool,
    ) -> Result<Ran, String> {
        let published = self.publish(donors, job)?;
        self.event(
            "donor",
            &format!("v{id}: published as donor job {published}"),
        );
        // Compare-only donors get a duplicate of the same candidate: their receipts are
        // recorded as comparisons and never decide this validation.
        let duplicate = if donors.store.compare_only.is_empty() {
            None
        } else {
            match donors
                .store
                .get(&published)
                .and_then(|main| donors.store.publish_compare_duplicate(&main))
            {
                Ok(dup) => {
                    lock(&donors.published).push((dup.id.clone(), job.commit.clone()));
                    self.event(
                        "donor",
                        &format!("v{id}: published as compare-only duplicate {}", dup.id),
                    );
                    Some(dup.id)
                }
                Err(error) => {
                    self.event(
                        "donor",
                        &format!("v{id}: compare-only duplicate not published: {error}"),
                    );
                    None
                }
            }
        };
        let claim_timeout = Duration::from_secs(self.config.donors.claim_timeout());
        let mut waiting_since = Instant::now();
        let mut could_not_run = 0;
        let mut unattested = 0;
        let started = Instant::now();
        let stopped = |cancelled: bool, interrupted: Option<String>| Ran {
            results: TestResults::default(),
            exit: None,
            elapsed: started.elapsed(),
            log: dir.join("run.log"),
            cancelled,
            interrupted,
            handle: None,
            refused: false,
            flaky_passes: Vec::new(),
            infra_blocked: Vec::new(),
            rerun_exempt: Vec::new(),
            suspect: Vec::new(),
            cannot_execute: None,
            effective_selection: None,
            cpu: None,
            donor: None,
            early_red: false,
            printed_tool_identity: std::collections::BTreeMap::new(),
        };
        loop {
            if let Err(why) = crate::interrupt::check("a donor receipt arrived") {
                let _ = donors.store.cancel(&published, "the queue is stopping");
                return Ok(stopped(true, Some(why)));
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = donors
                    .store
                    .cancel(&published, "the candidate was discarded");
                return Ok(stopped(true, None));
            }
            // After a stop decision a refused job is never re-leased: cancel
            // it here instead of waiting for another donor attempt. Rooted
            // jobs are detached, not cancelled (their green may be kept).
            if self.stopping.load(Ordering::Relaxed) && !job.rooted {
                let _ = donors.store.cancel(&published, "the run is stopping");
                return Ok(stopped(true, None));
            }
            let record = donors.store.get(&published)?;
            for entry in record.could_not_run.iter().skip(could_not_run) {
                // No verdict: the job is queued again; the operator should look at that donor.
                let alarm = format!(
                    "v{id}: ALARM: donor job {published}: {entry} reported that validation could \
                     not run; no verdict, queued again"
                );
                eprintln!("merge-queue: {alarm}");
                self.event("donor", &alarm);
            }
            could_not_run = record.could_not_run.len();
            for entry in record.tool_identity_unattested.iter().skip(unattested) {
                // Accepted, but the tree that ran is unattested (#1049): the
                // operator watches this reach zero before opting into
                // `require_tool_identity_lines`.
                let alarm = format!(
                    "v{id}: ALARM: donor job {published}: {entry}; accepted unattested \
                     (require_tool_identity_lines is off)"
                );
                eprintln!("merge-queue: {alarm}");
                self.event("donor", &alarm);
            }
            unattested = record.tool_identity_unattested.len();
            match record.state {
                crate::donor::JobState::Done => {
                    let receipt = record.receipt.ok_or_else(|| {
                        format!("donor job {published} is done without a receipt")
                    })?;
                    self.event(
                        "donor",
                        &format!(
                            "v{id}: receipt from {} on {}",
                            receipt.donor.name, receipt.donor.host
                        ),
                    );
                    if let Some(dup) = &duplicate {
                        // Best effort: a duplicate still running compares nothing yet;
                        // its receipt stays on its own job for the operator.
                        let _ = donors.store.record_comparison(&published, dup);
                    }
                    return receipt_ran(&receipt, dir);
                }
                crate::donor::JobState::Cancelled
                    if record.could_not_run.len() >= donors.store.could_not_run_limit =>
                {
                    // Donors never ran it: no verdict; the batch is refused (and deferred,
                    // within the deferral bound) like a validator that cannot execute.
                    let mut ran = stopped(false, None);
                    ran.refused = true;
                    ran.cannot_execute = Some(format!(
                        "{} on donors: job {published} collected {} could-not-run receipts \
                         (the bound): {}",
                        crate::validate::CANNOT_EXECUTE,
                        record.could_not_run.len(),
                        record.could_not_run.join("; ")
                    ));
                    return Ok(ran);
                }
                crate::donor::JobState::Cancelled => {
                    // Cancelled by something other than this run (the stale
                    // sweep, an operator, another run's pruning): this run's
                    // own cancellations return above via the cancel flag, so
                    // anything reaching here carries no verdict. Refuse the
                    // batch like a validator that could not execute: its
                    // changes stay queued with no strike, and the run goes
                    // on instead of ending on the head loop's `?`.
                    let why = record
                        .history
                        .iter()
                        .rev()
                        .find(|line| line.contains("cancelled:"))
                        .map(|line| line.as_str())
                        .unwrap_or("cancelled outside this run");
                    // A stale cancellation is not a refusal: the candidate
                    // can never land as published, so retrying it as a
                    // refusal (see `refused_again`) republishes the identical
                    // stale candidate, which the stale sweep cancels again.
                    // Return a cancelled result instead: the flight is then
                    // recomposed on the current base at its decision, like
                    // any stale root.
                    let base_now = lock(&self.base).clone();
                    let stale = why.contains("stale: the base moved")
                        || (!base_now.is_empty()
                            && !self.git.is_ancestor(&base_now, &job.commit).unwrap_or(true));
                    if stale {
                        self.event(
                            "donor",
                            &format!(
                                "v{id}: donor job {published} was cancelled as stale \
                                 ({why}); no verdict, the batch is recomposed on the \
                                 current base"
                            ),
                        );
                        let mut ran = stopped(true, None);
                        ran.cannot_execute = Some(format!(
                            "stale: donor job {published} was cancelled ({why}); \
                             recomposed on the current base"
                        ));
                        return Ok(ran);
                    }
                    self.event(
                        "donor",
                        &format!(
                            "v{id}: donor job {published} was cancelled outside this run \
                             ({why}); no verdict, the batch is refused and stays queued"
                        ),
                    );
                    let mut ran = stopped(false, None);
                    ran.refused = true;
                    ran.cannot_execute = Some(format!(
                        "{} on donors: job {published} was cancelled outside this run \
                         ({why}); no verdict",
                        crate::validate::CANNOT_EXECUTE
                    ));
                    return Ok(ran);
                }
                crate::donor::JobState::Leased => waiting_since = Instant::now(),
                crate::donor::JobState::Queued => {
                    // While every eligible donor is paused for a host fault, waiting
                    // is the right answer: their probes, not the claim timeout,
                    // decide when work resumes. With any eligible donor healthy
                    // (known to the store but not faulted), the normal claim
                    // timeout applies: a healthy donor that still does not claim
                    // is a claim problem, not a host pause.
                    if waiting_since.elapsed() > claim_timeout
                        && donors.store.every_eligible_donor_faulted(&record)
                    {
                        let faults = donors
                            .store
                            .host_fault_details()
                            .into_iter()
                            .map(|(donor, reason, since, at, result, operator)| {
                                if operator {
                                    format!(
                                        "donor {donor} held by operator: {reason} \
                                         (since {since}); last probe {at} {result}"
                                    )
                                } else {
                                    format!(
                                        "donor {donor} faulted since {since}: {reason}; \
                                         last probe {at} {result}"
                                    )
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        self.event(
                            "donor",
                            &format!(
                                "v{id}: ALARM: job {published} has gone unleased for \
                                 {}s while every eligible donor is faulted ({faults}); \
                                 published jobs stay queued until a probe passes",
                                waiting_since.elapsed().as_secs()
                            ),
                        );
                        waiting_since = Instant::now();
                    }
                    if waiting_since.elapsed() > claim_timeout {
                        let _ = donors.store.cancel(&published, "no donor took it in time");
                        return Err(format!(
                            "no donor took job {published} for {}s (attempts so far: {}); is a donor running (`merge-queue donor run`), and do its tools match? Nothing was ejected",
                            claim_timeout.as_secs(),
                            record.attempts
                        ));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The policy's selection for `commit` relative to `base`.
    /// Whether `prs` can validate on the base beside the batches in flight: no shared
    /// change, no textual conflict, and no dependency in either direction, per the plan.
    fn batch_disjoint(&self, prs: &[i64], in_flight: &[i64]) -> bool {
        if prs.is_empty() || in_flight.is_empty() {
            return false;
        }
        let plan = &lock(&self.report).plan;
        let flying: BTreeSet<i64> = in_flight.iter().copied().collect();
        if prs.iter().any(|pr| flying.contains(pr)) {
            return false;
        }
        let conflicts = plan.conflicts.iter().any(|c| {
            (prs.contains(&c.a) && flying.contains(&c.b))
                || (prs.contains(&c.b) && flying.contains(&c.a))
        });
        let depends = plan.dependencies.iter().any(|(before, after)| {
            (prs.contains(before) && flying.contains(after))
                || (prs.contains(after) && flying.contains(before))
        });
        !conflicts && !depends
    }

    /// Cancel every rooted flight in `flights`, wait for each to stop, and put its
    /// changes back at the front of `pending` in their original order. This is the
    /// same cancellation path a discarded stacked batch takes: the cancel flag is
    /// set and the loop waits for the validation to report, storing results that
    /// arrive meanwhile for batches that are kept. The rooted slot is freed at
    /// once, so the caller can refill the window in the same iteration.
    fn cancel_rooted(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
        why: &str,
    ) {
        self.cancel_rooted_where(flights, rx, pending, why, &|_| true);
    }

    /// [`Runner::cancel_rooted`] for the rooted flights `which` picks; the rest stay.
    fn cancel_rooted_where(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
        why: &str,
        which: &dyn Fn(&Flight) -> bool,
    ) {
        let mut kept: VecDeque<Flight> = VecDeque::new();
        let mut cancelled: Vec<Flight> = Vec::new();
        while let Some(flight) = flights.pop_front() {
            if flight.rooted && which(&flight) {
                cancelled.push(flight);
            } else {
                kept.push_back(flight);
            }
        }
        if cancelled.is_empty() {
            *flights = kept;
            return;
        }
        // Probes of a cancelled root follow it: their verdict decides nothing.
        let mut kept = follow_dropped_reds(kept, &mut cancelled);
        for flight in &cancelled {
            flight.cancel.store(true, Ordering::Relaxed);
        }
        let mut waiting: BTreeSet<u64> = cancelled
            .iter()
            .filter(|flight| flight.result.is_none())
            .map(|flight| flight.id)
            .collect();
        while !waiting.is_empty() {
            match rx.recv() {
                Ok((id, result)) => {
                    if waiting.remove(&id) {
                        if let Some(flight) = cancelled.iter_mut().find(|flight| flight.id == id) {
                            flight.result = Some(result);
                        }
                    } else if let Some(flight) = kept.iter_mut().find(|flight| flight.id == id) {
                        flight.result = Some(result);
                    }
                }
                Err(_) => break,
            }
        }
        // A rooted green cancelled as stale is still a green on its base:
        // remember it for a stale-green stacking decision on its rebuild.
        for flight in &cancelled {
            if flight
                .result
                .as_ref()
                .is_some_and(|result| result.as_ref().is_ok_and(|(_, ran)| ran.green()))
            {
                self.record_stale_green(&flight.candidate);
            }
        }
        let prs: Vec<i64> = cancelled
            .iter()
            .flat_map(|flight| flight.candidate.prs.iter().copied())
            .collect();
        for flight in cancelled.into_iter().rev() {
            if flight.probe_for.is_none() {
                pending.push_front(flight.candidate.prs);
            }
        }
        *flights = kept;
        self.event(
            "disjoint-root-cancelled",
            &format!(
                "{} cancelled: {why}; its changes go back to the front of the queue to \
                 be rebuilt on the new base",
                list(&prs)
            ),
        );
    }

    /// Discard a stack whose bottom no longer stands on the refreshed base:
    /// an external landing moved the base under it, so every stacked flight
    /// above re-plans onto the new base instead of landing (or waiting to
    /// land) on a validation that assumed the moved base. Rooted flights
    /// keep their own stale handling (`cancel_stale_rooted`).
    fn cancel_stale_stacked(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
    ) {
        // Only the main stack's bottom stands on the recorded base; a
        // stacked flight on a disjoint root stands on that root and keeps
        // the root's own stale handling.
        let recorded = lock(&self.base).clone();
        let bottom = flights.iter().find(|flight| {
            flight.stacked
                && flight.probe_for.is_none()
                && flight.red_work.is_none()
                && flight.candidate.parent == recorded
        });
        let Some(bottom) = bottom else {
            return;
        };
        let parent = bottom.candidate.parent.clone();
        let prs = bottom.candidate.prs.clone();
        let Ok(fresh) = self.current_base() else {
            return;
        };
        if parent == fresh {
            return;
        }
        *lock(&self.base) = fresh.clone();
        self.event(
            "stale-stack",
            &format!(
                "the base moved from {} to {} under {}; the stack re-plans onto the new base",
                short(&parent),
                short(&fresh),
                list(&prs)
            ),
        );
        self.discard(flights, rx, pending, "the stack's base moved");
    }

    /// Cancel a rooted flight whose parent is no longer the base: it can never
    /// land as built, so it must not hold its slot or spend the rest of its
    /// validation. A rooted batch only ever lands on its own parent.
    fn cancel_stale_rooted(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
    ) {
        let base = lock(&self.base).clone();
        // Kept stale roots that a donor is already running finish and are
        // decided (green: requeued at the front for a rebuild; red: decided as
        // usual) instead of being cancelled the moment the base moves. One no
        // donor has started is cancelled as without the flag, with no strike:
        // dispatched on the old base, a validator that insists on a fresh base
        // refuses it every time, and even a green could not land as built
        // (#915 merge-queue-keep-running-roots-only).
        if self.config.keep_stale_roots {
            if flights.iter().any(|flight| {
                flight.rooted && flight.candidate.parent != base && self.root_unstarted(flight)
            }) {
                // The reason names what actually happened to the job: a
                // never-started one gets the old text, a requeued one (a
                // donor started it, it came back could-not-run or its lease
                // expired) names the requeue and its attempt history, which
                // is also written onto the job's own record.
                let stale: Vec<&Flight> = flights
                    .iter()
                    .filter(|flight| {
                        flight.rooted
                            && flight.candidate.parent != base
                            && self.root_unstarted(flight)
                    })
                    .collect();
                let reason = stale
                    .first()
                    .map(|flight| self.stale_root_reason(flight))
                    .unwrap_or_else(|| {
                        "the base moved from the commit it was built on before any donor \
                         started it"
                            .to_owned()
                    });
                if let Some(donors) = self
                    .donors
                    .as_ref()
                    .filter(|donors| donors.mode == crate::state::Offload::Decide)
                {
                    if let Ok(jobs) = donors.store.jobs() {
                        for flight in &stale {
                            for job in jobs.iter().filter(|job| {
                                job.commit == flight.candidate.tip
                                    && !job.compare_only
                                    && job.state != crate::donor::JobState::Cancelled
                            }) {
                                let _ = donors.store.note_history(
                                    &job.id,
                                    &format!(
                                        "cancelled as a stale root on a moved base: {}",
                                        job.attempt_summary()
                                    ),
                                );
                            }
                        }
                    }
                }
                self.cancel_rooted_where(flights, rx, pending, &reason, &|flight| {
                    flight.candidate.parent != base && self.root_unstarted(flight)
                });
            }
            return;
        }
        if flights
            .iter()
            .any(|flight| flight.rooted && flight.candidate.parent != base)
        {
            self.cancel_rooted(
                flights,
                rx,
                pending,
                "the base moved from the commit it was built on",
            );
        }
    }

    /// Why a stale rooted `flight` is being cancelled, from its donor
    /// jobs' records: the old "before any donor started it" only when no
    /// donor ever started it; for a job queued again after attempts, the
    /// reason names the requeue and the attempt history (counts of
    /// could-not-run receipts and expired leases, and the donors).
    fn stale_root_reason(&self, flight: &Flight) -> String {
        let never = "the base moved from the commit it was built on before any donor \
                     started it"
            .to_owned();
        let Some(donors) = self
            .donors
            .as_ref()
            .filter(|donors| donors.mode == crate::state::Offload::Decide)
        else {
            return never;
        };
        let Ok(jobs) = donors.store.jobs() else {
            return never;
        };
        let mut summaries: Vec<String> = jobs
            .iter()
            .filter(|job| {
                job.commit == flight.candidate.tip
                    && !job.compare_only
                    && job.state != crate::donor::JobState::Cancelled
            })
            .filter(|job| job.was_started())
            .map(|job| job.attempt_summary())
            .collect();
        if summaries.is_empty() {
            return never;
        }
        summaries.sort();
        summaries.dedup();
        format!(
            "the base moved while its job was requeued after could-not-run ({})",
            summaries.join("; ")
        )
    }

    /// Whether no donor has admitted validating rooted `flight`: its donor
    /// job is still queued or leased-but-unadmitted, or not yet published.
    /// A lease alone does not start it; admission does. Validated on this
    /// host, or by donors that only compare, a flight started when it was
    /// dispatched (#915 merge-queue-keep-running-roots-only).
    fn root_unstarted(&self, flight: &Flight) -> bool {
        if flight.result.is_some() {
            return false;
        }
        let Some(donors) = self
            .donors
            .as_ref()
            .filter(|donors| donors.mode == crate::state::Offload::Decide)
        else {
            return false;
        };
        // Every deciding job published for its candidate, settled or not:
        // only one protected from stale cancellation (admitted, or leased
        // by a donor that never declared admission reporting) has started.
        let Ok(jobs) = donors.store.jobs() else {
            return false;
        };
        jobs.iter()
            .filter(|job| job.commit == flight.candidate.tip && !job.compare_only)
            .filter(|job| job.state != crate::donor::JobState::Cancelled)
            .all(|job| !job.stale_protected())
    }

    /// Promote a rooted flight that has become decidable (every batch it
    /// jumped over is decided, and its parent is still the base, so nothing
    /// it jumped over landed) to an ordinary stacked head: batches refilling
    /// the window now build on its tip, so when it lands they land straight
    /// after it instead of going stale on the base and rebuilding. It stays
    /// `rooted`, so a base move ahead of it still cancels it, and if it comes
    /// back red the batches built on it are discarded with it, as for any
    /// stacked head.
    fn promote_decidable_roots(&self, flights: &mut VecDeque<Flight>) {
        let base = lock(&self.base).clone();
        let promoted: Vec<usize> = flights
            .iter()
            .enumerate()
            .filter(|(_, flight)| {
                flight.rooted
                    && !flight.stacked
                    && flight.candidate.parent == base
                    && rooted_decidable(flight, flights)
            })
            .map(|(index, _)| index)
            .collect();
        for index in promoted {
            let flight = &mut flights[index];
            flight.stacked = true;
            self.event(
                "disjoint-root-promoted",
                &format!(
                    "{} promoted to the stack head (nothing it jumped over landed); \
                     later batches build on its tip",
                    list(&flight.candidate.prs)
                ),
            );
        }
    }

    /// Record every flight a discard dropped: one event per flight and,
    /// for a batch flight, one item history line per change, each naming
    /// the discarded result. No validation is thrown away silently.
    fn log_discarded(&self, dropped: &[DroppedFlight], why: &str) {
        for flight in dropped {
            let verdict = discarded_verdict(flight.result.as_ref());
            self.event(
                "flight-discarded",
                &format!(
                    "{} discarded ({why}); its {verdict} is thrown away",
                    list(&flight.prs)
                ),
            );
            if flight.probe {
                continue;
            }
            let mut items = lock(&self.items);
            for pr in &flight.prs {
                if let Some(item) = items.get_mut(pr) {
                    item.log(
                        "flight-discarded",
                        format!("discarded ({why}); its {verdict} is thrown away; requeued to be rebuilt"),
                    );
                    let _ = self.state.save_item(item);
                }
            }
        }
    }

    /// [`discard`] with its drops recorded (see [`Self::log_discarded`]).
    fn discard(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
        why: &str,
    ) {
        let dropped = discard(flights, rx, pending);
        self.log_discarded(&dropped, why);
    }

    /// [`discard_detached`] with its drops recorded.
    fn discard_detached(
        &self,
        flights: &mut VecDeque<Flight>,
        pending: &mut VecDeque<Vec<i64>>,
        why: &str,
    ) {
        let dropped = discard_detached(flights, pending);
        self.log_discarded(&dropped, why);
    }

    /// [`cut_after`] with its drops recorded.
    fn cut_after(
        &self,
        flights: &mut VecDeque<Flight>,
        index: usize,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
        why: &str,
    ) {
        let dropped = cut_after(flights, index, rx, pending);
        self.log_discarded(&dropped, why);
    }

    /// [`discard_descendants`] with its drops recorded.
    fn discard_descendants(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
        ancestor: &Candidate,
        why: &str,
    ) {
        let dropped = discard_descendants(flights, rx, pending, ancestor, &self.git);
        self.log_discarded(&dropped, why);
    }

    /// Requeue the stale green rooted flight at `index` for a rebuild on
    /// the current base, at once: disjoint by construction, its decision
    /// waits on no other root. Only batches built on its candidate are
    /// discarded with it.
    fn requeue_stale_green_root(
        &self,
        flights: &mut VecDeque<Flight>,
        rx: &mpsc::Receiver<(u64, JobResult)>,
        pending: &mut VecDeque<Vec<i64>>,
        index: usize,
    ) {
        let stale = flights.remove(index).expect("stale root flight");
        let parent = stale.candidate.parent.clone();
        {
            let mut items = lock(&self.items);
            for pr in &stale.candidate.prs {
                if let Some(item) = items.get_mut(pr) {
                    item.log(
                        "green-stale-root",
                        format!(
                            "green at {} (the base it was built on); \
                             requeued at the front to be rebuilt",
                            short(&parent)
                        ),
                    );
                    let _ = self.state.save_item(item);
                }
            }
        }
        self.event(
            "stale-root-green",
            &format!(
                "{} was green at {} after the base moved; \
                 requeued at the front to be rebuilt",
                list(&stale.candidate.prs),
                short(&parent)
            ),
        );
        self.record_stale_green(&stale.candidate);
        self.discard_descendants(
            flights,
            rx,
            pending,
            &stale.candidate,
            "built on a stale green root",
        );
        pending.push_front(stale.candidate.prs.clone());
    }

    /// The next flight that may be decided now, preserving plan order
    /// except across stale still-running disjoint roots (they cannot land
    /// as built, so they block nothing disjoint from them). The front
    /// flight keeps every existing decision path; a later flight is
    /// eligible only as a plain green standing on the current base, with
    /// no dependency still in flight or pending and no plan conflict
    /// with the stale roots it skips.
    /// Whether `flight` never started: it was published for donors and its
    /// job still sits queued, so no validation was spent on it (never
    /// claimed, or claimed and given back unvalidated; #1196 front-starve).
    /// Only a donor flight can be unstarted; a local validation starts
    /// with its flight. An unreadable job record reads as started
    /// (blocking is the safe direction).
    fn flight_unstarted(&self, flight: &Flight) -> bool {
        let Some(donors) = &self.donors else {
            return false;
        };
        let job_id = {
            let published = lock(&donors.published);
            published
                .iter()
                .find(|(_, commit)| commit == &flight.candidate.tip)
                .map(|(id, _)| id.clone())
        };
        let Some(job_id) = job_id else {
            return false;
        };
        donors
            .store
            .get(&job_id)
            .is_ok_and(|job| job.state == crate::donor::JobState::Queued)
    }

    /// Record the current serve order for donor claims (#1196
    /// front-starve): when it changes, the plan generation advances and
    /// queued donor jobs are restamped with their position, so an index
    /// matched to a superseded plan stops counting at claim time. `tips`
    /// names the candidate tip at each leading (flight) position of
    /// `order`, for restamping already-published jobs.
    fn update_claim_order(&self, order: Vec<Vec<i64>>, tips: &[String]) {
        {
            let mut current = lock(&self.claim_order);
            if *current == order {
                return;
            }
            *current = order;
        }
        let generation = {
            let mut generation = lock(&self.plan_generation);
            *generation += 1;
            *generation
        };
        let Some(donors) = &self.donors else {
            return;
        };
        let published = lock(&donors.published).clone();
        let restamps: Vec<(String, Option<usize>)> = published
            .iter()
            .filter_map(|(id, commit)| {
                tips.iter()
                    .position(|tip| tip == commit)
                    .map(|position| (id.clone(), Some(position)))
            })
            .collect();
        let _ = donors.store.set_plan_generation(generation, &restamps);
    }

    fn next_decidable_index(
        &self,
        flights: &VecDeque<Flight>,
        pending: &VecDeque<Vec<i64>>,
    ) -> Option<usize> {
        let base = lock(&self.base).clone();
        for (index, flight) in flights.iter().enumerate() {
            if flight.probe_for.is_some() {
                if index == 0 {
                    return flight.result.is_some().then_some(0);
                }
                continue;
            }
            if flight.red_work.is_some() {
                return (index == 0 && flight.result.is_some()).then_some(0);
            }
            if flight.result.is_none() {
                if flight.rooted && flight.candidate.parent != base {
                    continue;
                }
                // An unstarted front (its donor job was never claimed, so
                // no validation was spent on it) blocks nothing (#1196
                // front-starve): a green disjoint root behind it may land
                // first, and the front just rebuilds on the new base.
                if self.flight_unstarted(flight) {
                    continue;
                }
                return None;
            }
            if index == 0 {
                return Some(0);
            }
            let Some(Ok((_, ran))) = &flight.result else {
                return None;
            };
            if !ran.green() || !ran.flaky_passes.is_empty() || !ran.infra_blocked.is_empty() {
                return None;
            }
            if flight.candidate.parent != base {
                return None;
            }
            let wanted: BTreeSet<i64> = {
                let deps = lock(&self.deps).clone();
                let mut wanted: BTreeSet<i64> = BTreeSet::new();
                let mut queue: Vec<i64> = flight.candidate.prs.clone();
                while let Some(pr) = queue.pop() {
                    if let Some(beneath) = deps.get(&pr) {
                        for dep in beneath {
                            if wanted.insert(*dep) {
                                queue.push(*dep);
                            }
                        }
                    }
                }
                wanted
            };
            let own: BTreeSet<i64> = flight.candidate.prs.iter().copied().collect();
            let dep_in_flight = flights.iter().enumerate().any(|(other_index, other)| {
                other_index != index
                    && other
                        .candidate
                        .prs
                        .iter()
                        .any(|pr| wanted.contains(pr) && !own.contains(pr))
            });
            let dep_pending = pending
                .iter()
                .flatten()
                .any(|pr| wanted.contains(pr) && !own.contains(pr));
            if dep_in_flight || dep_pending {
                return None;
            }
            let ahead: Vec<i64> = flights
                .iter()
                .take(index)
                .flat_map(|other| other.candidate.prs.iter().copied())
                .collect();
            if !ahead.is_empty() && !self.batch_disjoint(&flight.candidate.prs, &ahead) {
                return None;
            }
            return Some(index);
        }
        None
    }

    /// Whether every change in `prs` is peripheral in the current plan.
    fn all_peripheral(&self, prs: &[i64]) -> bool {
        if prs.is_empty() || !self.config.peripheral.enabled() {
            return false;
        }
        let report = lock(&self.report);
        prs.iter().all(|pr| {
            report
                .plan
                .items
                .iter()
                .any(|item| item.pr == *pr && item.peripheral)
        })
    }

    fn select(&self, commit: &str, base: &str) -> Result<Chosen, String> {
        self.select_peripheral(commit, base, false)
    }

    fn select_peripheral(
        &self,
        commit: &str,
        base: &str,
        peripheral: bool,
    ) -> Result<Chosen, String> {
        let slot = self.slots.take();
        let result = self.slots.checkout(slot, commit).and_then(|checkout| {
            self.validator
                .select_with(&checkout, base, commit, peripheral)
        });
        self.slots.give(slot);
        result
    }

    /// Execute the run. Errors after the run started stop it and are recorded in the report.
    pub fn run(self) -> Result<RunReport, String> {
        // Accepted rulings before anything else: a ruling given before its hold expired is
        // honoured, and its landing comes before any new batch is built on the base.
        let ruled = {
            let (_tx, rx) = mpsc::channel::<(u64, JobResult)>();
            let rulings = self.accepted_rulings(&BTreeSet::new());
            self.act_on_rulings(rulings, &mut VecDeque::new(), &rx, &mut VecDeque::new())
        };
        if let Err(error) = self.release_expired_flaky_holds() {
            self.event(
                "green-flaky-hold-expired",
                &format!("could not release expired GREEN_FLAKY holds: {error}"),
            );
        }
        if let Err(error) = self.resume_suspects() {
            self.event(
                "suspect-flake",
                &format!("held reruns not resumed: {error}"),
            );
        }
        // Exact merges the branch rules forbid are held before any
        // validation is spent on them (submitted before the check existed,
        // or with rules that changed since submission).
        if let Err(error) = self.hold_exact_forbidden() {
            self.event("exact", &format!("exact rule check failed: {error}"));
        }
        if self.options.with_peers {
            if let Err(error) = self.run_peers() {
                self.event("peers", &format!("could not drain peers: {error}"));
            }
        }
        // Kept green validations from an earlier stopped run land first, on
        // their own validation, before anything new is planned (see
        // `land_kept`); a stop there (a push still failing) ends this run too,
        // with the entries still kept.
        let mut stop = match ruled {
            Ok(Some(stop)) => stop,
            Ok(None) => match self.land_kept() {
                Ok(Some(stop)) => stop,
                Ok(None) => match self.drive() {
                    Ok(stop) => stop,
                    // A drain declining to start a validation stops the run; it is not a failure.
                    Err(error) if error.contains(crate::drain::DRAINED) => error,
                    Err(error) => format!("error: {error}"),
                },
                Err(error) => format!("error: {error}"),
            },
            Err(error) => format!("error: {error}"),
        };
        // Requests recorded while this run held the lock, for changes that
        // were in flight when intake was taken, are applied now that
        // nothing is in flight (a mark-exact a busy peer was asked for, a
        // withdrawal, a retry): the peer's next holder must see them
        // applied, not waiting.
        if let Some(writer) = self.writer {
            if !self.simulating() {
                match crate::intake::apply_except(
                    self.state,
                    &self.config,
                    writer,
                    &BTreeSet::new(),
                ) {
                    Ok(applied) => {
                        for one in &applied {
                            let line = one.line();
                            self.event("intake", &line);
                            lock(&self.report).intake.push(line);
                        }
                    }
                    Err(error) => {
                        self.event(
                            "intake",
                            &format!("recorded requests not applied at the run's end: {error}"),
                        );
                    }
                }
            }
        }
        if !stop.is_empty() {
            self.log_stopped(&stop, &[]);
        }
        if self.options.widen && stop.is_empty() {
            if self.simulating() {
                self.event(
                    "widen",
                    "skipped: obligations are real state and this run is simulated",
                );
            } else if let Err(error) = self.widen() {
                stop = format!("widen failed: {error}");
            }
        }
        self.finish(stop)
    }

    /// Drain every peer queue that holds a change some queued change here requires.
    fn run_peers(&self) -> Result<(), String> {
        let items: Vec<Item> = lock(&self.items).values().cloned().collect();
        let holds = ops::peer_holds(&self.config, &items)?;
        let needed: BTreeSet<String> = items
            .iter()
            .filter(|item| holds.contains_key(&item.pr))
            .flat_map(|item| item.requires.iter().map(|r| r.peer.clone()))
            .collect();
        for name in needed {
            let peer = ops::peer(&self.config, &name)?;
            let _lock = peer.state.lock()?;
            self.event("peers", &format!("draining {name} first"));
            let options = RunOptions {
                widen: false,
                with_peers: false,
                ..self.options.clone()
            };
            let report = Runner::new(&peer.state, options)?.holding(&_lock).run()?;
            lock(&self.report).peer_runs.push(PeerRun {
                peer: name.clone(),
                run: report.run.clone(),
                landed: report.landed.iter().flat_map(|l| l.prs.clone()).collect(),
                ejected: report.ejected.iter().map(|e| e.pr).collect(),
                stopped: report.stopped.clone(),
            });
        }
        Ok(())
    }

    fn finish(&self, stop: String) -> Result<RunReport, String> {
        self.prune_donor_jobs(true);
        if self.options.wait_for_background {
            if self.hosting.is_some() {
                wait_for_closes();
            }
            crate::suspect::wait(
                self.config.validator.suspect_flake_timeout() + SUSPECT_HOLD_MARGIN,
            );
        }
        self.record_closes();
        if let Err(error) = self.settle_suspects() {
            self.event(
                "suspect-flake",
                &format!("rerun verdicts not read: {error}"),
            );
        }
        let report = {
            let mut report = lock(&self.report).clone();
            report.stopped = stop;
            report.base_end = lock(&self.base).clone();
            report.wall_s = self.started.elapsed().as_secs_f64();
            report.max_concurrent = max_concurrent(&report.validations);
            let landed: usize = report.landed.iter().map(|landed| landed.prs.len()).sum();
            report.prs_per_hour = if report.wall_s > 0.0 {
                landed as f64 * 3600.0 / report.wall_s
            } else {
                0.0
            };
            report
        };
        // Green validations that did not land stay usable by the next run
        // while the base has not moved under them (see `land_kept`).
        self.save_kept_validations(&report);
        write_json(&self.run_dir.join("report.json"), &report)?;
        std::fs::write(self.run_dir.join("report.md"), render_report(&report))
            .map_err(|error| format!("cannot write report: {error}"))?;
        // One decision record per validation. The log is an observation, so a failure to write
        // it is reported and never fails the run.
        if let Err(error) = self.log_decisions(&report) {
            self.event("decisions", &format!("decision log not written: {error}"));
        }
        Ok(report)
    }

    /// Append this run's validations to the decision log (see [`crate::decisions`]).
    fn log_decisions(&self, report: &RunReport) -> Result<(), String> {
        if report.validations.is_empty() {
            return Ok(());
        }
        let value = serde_json::to_value(report)
            .map_err(|error| format!("cannot encode the run report: {error}"))?;
        let items = lock(&self.items).clone();
        let (model, model_context) = if self.config.predict {
            (
                crate::predict::load(&self.state.root),
                crate::predict::ServeContext::from_state_with_items(&self.state.root, &items),
            )
        } else {
            (None, crate::predict::ServeContext::default())
        };
        let sources = crate::decisions::Sources {
            items: &items,
            git: Some(&self.git),
            priority: &self.config.priority,
            classifier_policy: &self.config.classifier.policy,
            prior: crate::decisions::prior_rates(&self.state.root),
            model,
            model_context,
        };
        let decisions = crate::decisions::from_report(&value, &sources, false);
        crate::decisions::append(&self.state.root, &decisions, &self.config.decisions)?;
        // The per-PR signal log gets the same validations, with attribution.
        if let Err(error) = crate::signal::append_validated(&self.state.root, &decisions) {
            self.event("signal", &format!("signal log not written: {error}"));
        }
        Ok(())
    }

    /// Plan, then drain. Returns the reason the run stopped early, or an empty string.
    ///
    /// Planning is pipelined with execution: the first batch comes from
    /// base probes plus cached pairwise results and starts validating at
    /// once, while a background thread probes the remaining pairs. The
    /// completed plan (identical to a one-shot plan) supplies every later
    /// batch. A dry run validates nothing, so it simply finishes the plan
    /// first and reports what it would do.
    fn drive(&self) -> Result<String, String> {
        let mut max_batch = self.options.max_batch.unwrap_or(self.config.max_batch);
        if self.config.land.driver == "command" && !self.config.land.allow_batches {
            max_batch = 1;
        }
        if self.options.dry_run {
            let plan = ops::plan(self.state, &self.config, max_batch)?;
            self.adopt_plan(&plan, false)?;
            let mut pending: VecDeque<Vec<i64>> =
                plan.batches.iter().map(|batch| batch.prs.clone()).collect();
            return self.dry_run(&mut pending);
        }
        let (partial, continuation) = ops::plan_staged(self.state, &self.config, max_batch)?;
        self.adopt_plan(&partial, false)?;
        self.event(
            "plan-first",
            &match partial.batches.first() {
                Some(batch) => format!(
                    "first batch {} ready from base and cached probes; planning continues in the background",
                    list(&batch.prs)
                ),
                None => "no first batch from base and cached probes; planning continues in the background".to_owned(),
            },
        );
        // Only the first batch is handed over now; the pipeline asks the
        // continuation for the rest once this batch is under way.
        let mut pending: VecDeque<Vec<i64>> = partial
            .batches
            .first()
            .map(|batch| vec![batch.prs.clone()])
            .unwrap_or_default()
            .into();
        self.pipeline(&mut pending, continuation, max_batch)
    }

    /// Record a plan as the run's current plan: dependencies, base,
    /// `plan.json`, the `plan` event and the report's plan. With
    /// `completed` the plan is the finished one, so dependencies are
    /// replaced (the first-stage plan may not know every ancestry edge
    /// yet) and the event is `plan-complete` instead.
    fn adopt_plan(&self, plan: &Plan, completed: bool) -> Result<(), String> {
        {
            let mut deps = lock(&self.deps);
            if completed {
                deps.clear();
            }
            for (before, after) in &plan.dependencies {
                deps.entry(*after).or_default().insert(*before);
            }
        }
        // The completed plan binds to the same base the run started on;
        // the live base (or its simulation) may already have advanced
        // past it with the first batch, so only the first adoption moves it.
        if !completed {
            *lock(&self.base) = plan.base_sha.clone();
            if self.simulating() {
                *lock(&self.simulated) = Some(plan.base_sha.clone());
            }
        }
        write_json(&self.run_dir.join("plan.json"), plan)?;
        self.ask_background(
            plan.batches
                .iter()
                .flat_map(|batch| batch.prs.iter().copied()),
        );
        self.event(
            if completed { "plan-complete" } else { "plan" },
            &format!(
                "{} batch(es), {} held, base {}",
                plan.batches.len(),
                plan.held.len(),
                short(&plan.base_sha)
            ),
        );
        let mut report = lock(&self.report);
        if report.base_start.is_empty() {
            report.base_start = plan.base_sha.clone();
        }
        report.plan = plan.clone();
        drop(report);
        self.update_claim_order(
            plan.batches.iter().map(|batch| batch.prs.clone()).collect(),
            &[],
        );
        Ok(())
    }

    /// Adopt the completed staged plan and replace `pending` (empty at
    /// this point) with its batches minus the changes already started, in
    /// plan order. A change the optimistic first batch already started is
    /// never handed out again; its fate is decided by that batch's own
    /// build and validation, exactly as a one-shot run would decide it.
    fn adopt_completed(
        &self,
        full: &Plan,
        started_prs: &BTreeSet<i64>,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<(), String> {
        self.adopt_plan(full, true)?;
        let remaining: VecDeque<Vec<i64>> = full
            .batches
            .iter()
            .map(|batch| {
                batch
                    .prs
                    .iter()
                    .copied()
                    .filter(|pr| !started_prs.contains(pr))
                    .collect::<Vec<_>>()
            })
            .filter(|prs: &Vec<i64>| !prs.is_empty())
            .collect();
        *pending = remaining;
        Ok(())
    }

    /// How long this run keeps taking in recorded requests: [`RunOptions::intake_for`]
    /// when the caller set one, else [`INTAKE_FOR`].
    fn intake_window(&self) -> Duration {
        self.options.intake_for.unwrap_or(INTAKE_FOR)
    }

    /// Whether this run may take in recorded requests now: it holds the writer lock for real
    /// (not a shadow or dry run) and has not been taking them for its intake window yet.
    fn takes_intake(&self) -> bool {
        self.writer.is_some() && !self.simulating() && self.started.elapsed() < self.intake_window()
    }

    /// Whether the one extra intake round past the intake window may run
    /// now (#1087): the window has closed, exactly one batch is left in
    /// flight (a probe beside its red batch counts as a second flight, so
    /// the round waits out a culprit search), and the round has not been
    /// spent yet in this run. The extension is bounded by that one round:
    /// the next run still reloads the configuration and the tools.
    fn late_intake_round(&self, flights: usize) -> bool {
        flights == 1
            && self.writer.is_some()
            && !self.simulating()
            && self.started.elapsed() >= self.intake_window()
            && !*lock(&self.late_intake_taken)
    }

    /// The tests to run again beside the run when `candidate`'s red run `ran` is a suspect flake
    /// ([`crate::suspect`]): a single change, red only on suspect tests, with
    /// `validator.suspect_flake_reruns` on and `confirm_reruns` off, and no suspect-flake rerun
    /// of its head yet.
    fn suspect_flake(&self, candidate: &Candidate, ran: &Ran) -> Option<BTreeSet<TestId>> {
        let validator = &self.config.validator;
        if !validator.suspect_flake_reruns
            || validator.confirm_reruns
            || self.simulating()
            || candidate.prs.len() != 1
        {
            return None;
        }
        let first = lock(&self.items)
            .get(&candidate.prs[0])
            .is_some_and(|item| item.suspect_reruns == 0);
        first.then(|| ran.suspect_only()).flatten()
    }

    /// Hold `candidate`'s change, validated as `vid` with `chosen`, while its suspect `tests` run
    /// again at its commit beside the run ([`crate::suspect`]). It sits out this run until the
    /// rerun's verdict comes ([`Self::settle_suspects`]); past the rerun's limit with no verdict,
    /// the hold expires and re-queues it like any expired hold.
    fn hold_suspect(
        &self,
        candidate: &Candidate,
        chosen: &Chosen,
        vid: usize,
        tests: &BTreeSet<TestId>,
    ) -> Result<(), String> {
        let pr = candidate.prs[0];
        let nodes: Vec<String> = tests.iter().map(ToString::to_string).collect();
        let until =
            retry_after_time(self.config.validator.suspect_flake_timeout() + SUSPECT_HOLD_MARGIN);
        let claim = ValidationClaim::new(
            chosen.selection.clone(),
            chosen.policy.clone(),
            candidate.tip.clone(),
        );
        let held = self.held_candidate(candidate, &claim, vid);
        lock(&self.excluded).insert(pr);
        {
            let mut items = lock(&self.items);
            if let Some(item) = items.get_mut(&pr) {
                item.flaky_nodes = nodes.clone();
                item.flaky_hold_until = until.clone();
                item.hold_verdict = crate::validate::SUSPECT_FLAKE_MARKER.to_owned();
                item.held_candidate = Some(held);
                item.accepted = None;
                item.suspect_reruns = item.suspect_reruns.saturating_add(1);
                item.deciding_report = self.run_dir.join("report.md").display().to_string();
                item.deciding_failed.clear();
                item.log(
                    "held-suspect-flake",
                    format!(
                        "{}: {} timed out or reached no verdict, seen once; rerunning them at {} \
                         beside the run, held until {until}",
                        crate::validate::SUSPECT_FLAKE_MARKER,
                        nodes.join(", "),
                        short(&candidate.tip)
                    ),
                );
                self.state.save_item(item)?;
            }
        }
        let tests: Vec<TestId> = tests.iter().cloned().collect();
        crate::suspect::ask(&self.state.root, &self.config, pr, &candidate.tip, &tests);
        self.event(
            "suspect-flake",
            &format!(
                "#{pr} red only on suspect tests ({}), seen once: held, rerunning them at {} \
                 beside the run",
                nodes.join(", "),
                short(&candidate.tip)
            ),
        );
        Ok(())
    }

    /// Act on the suspect-flake reruns that have ended ([`crate::suspect`]): a pass re-queues the
    /// change, with the tests that passed on the rerun recorded as GREEN_FLAKY in its history; a
    /// failure ejects it, seen twice; a rerun that could not run re-queues it, so that its next
    /// validation decides. Returns the changes re-queued, which this run may plan again.
    fn settle_suspects(&self) -> Result<Vec<i64>, String> {
        if self.simulating() {
            return Ok(Vec::new());
        }
        let held: Vec<(i64, String)> = lock(&self.items)
            .values()
            .filter(|item| {
                item.status == ItemStatus::Queued
                    && item.hold_verdict == crate::validate::SUSPECT_FLAKE_MARKER
            })
            .filter_map(|item| Some((item.pr, item.held_candidate.as_ref()?.tip.clone())))
            .collect();
        let mut requeued = Vec::new();
        for (pr, commit) in held {
            let Some(verdict) = crate::suspect::kept(&self.state.root, pr, &commit) else {
                continue;
            };
            if verdict.outcome == crate::suspect::FAIL {
                let failed: Vec<TestId> = verdict
                    .failed
                    .iter()
                    .filter_map(|test| TestId::parse(test).ok())
                    .collect();
                if let Some(item) = lock(&self.items).get_mut(&pr) {
                    item.clear_hold();
                }
                let suspect_reason = if failed.is_empty() {
                    format!(
                        "{} with #{pr} at {} and failed again on a rerun of that commit \
                         beside the run (seen twice; {}; log {})",
                        crate::validate::NO_RECORDED_RESULT,
                        short(&commit),
                        verdict.detail,
                        verdict.log
                    )
                } else {
                    format!(
                        "{} fail with #{pr} at {} and failed again on a rerun of that commit \
                         beside the run (seen twice; {}; log {})",
                        ids(&failed),
                        short(&commit),
                        verdict.detail,
                        verdict.log
                    )
                };
                self.eject(pr, "failed-tests", &suspect_reason, &failed)?;
            } else {
                let passed = verdict.outcome == crate::suspect::PASS;
                let note = {
                    let mut items = lock(&self.items);
                    let Some(item) = items.get_mut(&pr) else {
                        continue;
                    };
                    let nodes = item.flaky_nodes.join(", ");
                    item.clear_hold();
                    let note = if passed {
                        format!(
                            "{}: {nodes} passed on a rerun of {} beside the run after failing \
                             once; re-queued",
                            crate::validate::FLAKY_MARKER,
                            short(&commit)
                        )
                    } else {
                        format!(
                            "the rerun of {nodes} at {} could not run ({}); re-queued, and its \
                             next validation decides",
                            short(&commit),
                            verdict.detail
                        )
                    };
                    item.log(
                        if passed {
                            "suspect-flake-passed"
                        } else {
                            "suspect-flake-could-not-run"
                        },
                        note.clone(),
                    );
                    self.state.save_item(item)?;
                    note
                };
                lock(&self.excluded).remove(&pr);
                requeued.push(pr);
                self.event("suspect-flake", &format!("#{pr}: {note}"));
            }
            crate::suspect::forget(&self.state.root, pr);
        }
        Ok(requeued)
    }

    /// At the start of a run: act on reruns that ended while no run held the queue, and hand
    /// those of the changes still held to this process's worker again (one that ran in a process
    /// that stopped ended with it).
    fn resume_suspects(&self) -> Result<(), String> {
        self.settle_suspects()?;
        if self.simulating() {
            return Ok(());
        }
        let held: Vec<(i64, String, Vec<TestId>)> = lock(&self.items)
            .values()
            .filter(|item| {
                item.status == ItemStatus::Queued
                    && item.hold_verdict == crate::validate::SUSPECT_FLAKE_MARKER
            })
            .filter_map(|item| {
                let tests = item
                    .flaky_nodes
                    .iter()
                    .filter_map(|test| TestId::parse(test).ok())
                    .collect();
                Some((item.pr, item.held_candidate.as_ref()?.tip.clone(), tests))
            })
            .collect();
        for (pr, commit, tests) in held {
            crate::suspect::ask(&self.state.root, &self.config, pr, &commit, &tests);
        }
        Ok(())
    }

    /// Record on their items the closes the closer made (see [`Closer`]), under the writer lock,
    /// and take the recorded items into the run.
    fn record_closes(&self) {
        let Some(writer) = self.writer else {
            return;
        };
        if self.simulating() {
            return;
        }
        match crate::sync::record_closed(self.state, writer) {
            Ok(prs) if !prs.is_empty() => {
                {
                    let mut items = lock(&self.items);
                    for pr in &prs {
                        if let (Some(item), Ok(Some(fresh))) =
                            (items.get_mut(pr), self.state.item(*pr))
                        {
                            *item = fresh;
                        }
                    }
                }
                self.event("closed", &format!("{} closed beside the run", list(&prs)));
            }
            Ok(_) => {}
            Err(error) => self.event("closed", &format!("closes not recorded: {error}")),
        }
    }

    /// Apply the requests recorded for changes this run is not busy with (`busy`: in flight or
    /// set aside), then plan every queued change it is not busy with on top of `tip`, the
    /// candidate of its last batch in flight (or the base), and replace `pending` with the
    /// plan's batches. Nothing here stops the run: when the requests or the plan cannot be
    /// read, `pending` stays as it was and the changes wait for the next run.
    fn take_intake(
        &self,
        tip: &str,
        busy: &BTreeSet<i64>,
        in_flight: &BTreeSet<i64>,
        max_batch: usize,
        pending: &mut VecDeque<Vec<i64>>,
        view: &IntakeView,
    ) -> Result<(), String> {
        let Some(writer) = self.writer else {
            return Ok(());
        };
        self.record_closes();
        // A change a suspect-flake rerun cleared goes back into this run's plan.
        let mut released = self.settle_suspects().unwrap_or_else(|error| {
            self.event(
                "suspect-flake",
                &format!("rerun verdicts not read: {error}"),
            );
            Vec::new()
        });
        let retried = self.retried_holds();
        let mut busy: BTreeSet<i64> = busy
            .iter()
            .copied()
            .filter(|pr| !released.contains(pr) && !retried.contains(pr))
            .collect();
        // A withdrawal of a change with no running validation applies at
        // this cycle point, even when the run set the change aside (held
        // for a ruling, say): it is not in flight, so nothing is wasted.
        for pr in crate::intake::pending_withdrawals(self.state) {
            if !in_flight.contains(&pr) {
                busy.remove(&pr);
            }
        }
        // A submit at a NEW head for a change this run set aside (ejected,
        // most often) applies at this intake point too: the exclusion was
        // for the old head, never for the change. A submit at the SAME
        // excluded head also applies, once per run per change (#1050):
        // the operator who resubmits an ejected head has usually fixed
        // the validator, not the change. In-flight changes are
        // untouched: their validation finishes first.
        let mut resubmitted: BTreeSet<i64> = BTreeSet::new();
        let mut resubmitted_same: BTreeSet<i64> = BTreeSet::new();
        for (pr, head) in crate::intake::pending_submissions(self.state) {
            if head.is_empty() || !busy.contains(&pr) || in_flight.contains(&pr) {
                continue;
            }
            let excluded_head = lock(&self.items)
                .get(&pr)
                .map(|item| item.head.clone())
                .unwrap_or_default();
            if excluded_head.is_empty() {
                continue;
            }
            if head != excluded_head {
                busy.remove(&pr);
                resubmitted.insert(pr);
            } else if lock(&self.excluded).contains(&pr)
                && !lock(&self.resubmitted_same_head).contains(&pr)
            {
                busy.remove(&pr);
                resubmitted_same.insert(pr);
            }
        }
        // Priority edits apply first, even for a change in flight
        // (#1104): they disturb no validation, and the plan below is
        // the next decision that orders by them. Only the prioritize
        // requests go early; anything else waiting for a busy change
        // keeps waiting for `apply_except` and the run's end.
        let mut applied = crate::intake::apply_priorities(self.state, &self.config, writer);
        match crate::intake::apply_except(self.state, &self.config, writer, &busy) {
            Ok(mut rest) => applied.append(&mut rest),
            Err(error) => {
                self.event("intake", &format!("recorded requests not applied: {error}"));
                if applied.is_empty() {
                    return Ok(());
                }
            }
        }
        // A change held only until its owner's retry goes back into this run's plan once the
        // retry has applied; one whose retry was refused stays held.
        for pr in retried {
            let returned = matches!(
                self.state.item(pr),
                Ok(Some(item)) if item.status == ItemStatus::Queued && !held_until_retry(&item)
            );
            if returned {
                lock(&self.excluded).remove(&pr);
                released.push(pr);
                self.event(
                    "retry",
                    &format!("#{pr}: its owner's retry applied; planned again in this run"),
                );
            } else {
                busy.insert(pr);
            }
        }
        let busy = &busy;
        if applied.is_empty() && released.is_empty() {
            return Ok(());
        }
        for one in &applied {
            let line = one.line();
            self.event("intake", &line);
            lock(&self.report).intake.push(line);
        }
        // Applied withdrawals and new-head resubmissions end the change's
        // exclusion for this run: what was set aside was the old head, or a
        // change that is no longer in the queue at all.
        for one in &applied {
            if one.outcome.is_err() {
                continue;
            }
            if one.request.starts_with("withdraw") {
                lock(&self.excluded).remove(&one.pr);
            }
            if resubmitted.contains(&one.pr) && one.request.starts_with("submit") {
                lock(&self.excluded).remove(&one.pr);
                self.event(
                    "resubmit",
                    &format!(
                        "#{pr}: resubmitted at a new head; the stale exclusion for its old \
                         head is dropped and it is planned again in this run",
                        pr = one.pr
                    ),
                );
            }
            if resubmitted_same.contains(&one.pr) && one.request.starts_with("submit") {
                lock(&self.excluded).remove(&one.pr);
                lock(&self.resubmitted_same_head).insert(one.pr);
                self.event(
                    "resubmit",
                    &format!(
                        "#{pr}: resubmitted at the same head it was set aside at; planned \
                         again in this run (once per run per change; the earlier ejection \
                         stays on record)",
                        pr = one.pr
                    ),
                );
            }
        }
        self.refresh_publish_validator();
        if let Err(error) = self.plan_intake(tip, busy, max_batch, pending, view) {
            self.event(
                "plan-intake",
                &format!(
                    "cannot plan against {}: {error}; the changes wait for the next run",
                    short(tip)
                ),
            );
        }
        Ok(())
    }

    /// Whether a waiting request would apply at once even though its change
    /// is in `busy`: a withdrawal of a change with no running validation, a
    /// submit at a new head for a set-aside change that is not in flight,
    /// or a prioritize for any busy change, in flight included (see
    /// [`Self::take_intake`]).
    fn intake_unblocks(&self, busy: &BTreeSet<i64>, in_flight: &BTreeSet<i64>) -> bool {
        if crate::intake::pending_priorities(self.state)
            .iter()
            .any(|pr| busy.contains(pr))
        {
            return true;
        }
        if crate::intake::pending_withdrawals(self.state)
            .iter()
            .any(|pr| busy.contains(pr) && !in_flight.contains(pr))
        {
            return true;
        }
        crate::intake::pending_submissions(self.state)
            .into_iter()
            .any(|(pr, head)| {
                if head.is_empty() || !busy.contains(&pr) || in_flight.contains(&pr) {
                    return false;
                }
                let item_head = lock(&self.items)
                    .get(&pr)
                    .map(|item| item.head.clone())
                    .unwrap_or_default();
                if item_head.is_empty() {
                    return false;
                }
                // A new head always unblocks; the same head unblocks once
                // per run for a change this run excluded (#1050).
                head != item_head
                    || (lock(&self.excluded).contains(&pr)
                        && !lock(&self.resubmitted_same_head).contains(&pr))
            })
    }

    /// Reload the queue config for donor jobs published from now on
    /// (#1050): if the validator on disk differs from the one jobs
    /// currently carry, swap it in and record the change. Jobs are
    /// published per batch, so a batch never mixes two validators;
    /// local validations keep the validator this run started with.
    fn refresh_publish_validator(&self) {
        let Ok(fresh) = self.state.config() else {
            return;
        };
        let Ok(new_digest) = crate::donor::validator_digest(&fresh.validator) else {
            return;
        };
        let mut current = lock(&self.publish_validator);
        let Ok(old_digest) = crate::donor::validator_digest(&current) else {
            return;
        };
        if new_digest == old_digest {
            return;
        }
        *current = fresh.validator.clone();
        drop(current);
        // The tool identity donors must match is recomputed for the new
        // validator; if that fails, keep the old identity and say so.
        if let Some(donors) = &self.donors {
            match crate::donor::tool_identity(&fresh.validator, &fresh.repo) {
                Ok(tool) => *lock(&donors.tool) = tool,
                Err(error) => self.event(
                    "config-reload",
                    &format!("cannot recompute the donor tool identity for the new validator: {error}; published jobs keep the old identity"),
                ),
            }
        }
        self.event(
            "config-reload",
            &format!(
                "validator config changed on disk ({} -> {}); donor jobs published from now \
                 on carry the new validator, in-flight and already-published jobs keep theirs",
                short(&old_digest),
                short(&new_digest)
            ),
        );
    }

    /// The changes this run holds until their owner's `retry` (escalated, or held for a ruling)
    /// that a recorded `retry` names. Their requests apply at once rather than at the end of the
    /// run, which plans them again (see [`Self::take_intake`]).
    fn retried_holds(&self) -> BTreeSet<i64> {
        let retried = crate::intake::pending_retries(self.state);
        if retried.is_empty() {
            return retried;
        }
        let excluded = lock(&self.excluded).clone();
        let items = lock(&self.items);
        retried
            .into_iter()
            .filter(|pr| {
                excluded.contains(pr)
                    && items.get(pr).is_some_and(|item| {
                        item.status == ItemStatus::Queued && held_until_retry(item)
                    })
            })
            .collect()
    }

    /// The planning half of [`Self::take_intake`]; `pending` changes only when it succeeds.
    fn plan_intake(
        &self,
        tip: &str,
        busy: &BTreeSet<i64>,
        max_batch: usize,
        pending: &mut VecDeque<Vec<i64>>,
        view: &IntakeView,
    ) -> Result<(), String> {
        let records = self.state.items()?;
        {
            let mut items = lock(&self.items);
            for item in records {
                if !busy.contains(&item.pr) {
                    items.insert(item.pr, item);
                }
            }
        }
        let carried: BTreeSet<i64> = lock(&self.carried)
            .get(tip)
            .map(|prs| prs.iter().copied().collect())
            .unwrap_or_default();
        let skip: BTreeSet<i64> = busy.difference(&carried).copied().collect();
        let plan = ops::plan_on(self.state, &self.config, max_batch, tip, &carried, &skip)?;
        self.link_to_window(&plan, &carried)?;
        {
            let mut deps = lock(&self.deps);
            for (before, after) in &plan.dependencies {
                deps.entry(*after).or_default().insert(*before);
            }
        }
        let batches = self.isolate_solo(plan.batches.iter().map(|batch| batch.prs.clone()));
        self.event(
            "plan-intake",
            &self.describe_planned_batches(&batches, view, plan.held.len()),
        );
        self.ask_background(batches.iter().flatten().copied());
        *pending = batches;
        self.update_claim_order(
            view.flights
                .iter()
                .map(|flight| flight.prs.clone())
                .chain(pending.iter().cloned())
                .collect(),
            &view
                .flights
                .iter()
                .map(|flight| flight.tip.clone())
                .collect::<Vec<_>>(),
        );
        Ok(())
    }

    /// Name each planned batch's parent the way the fill loop will choose it
    /// from `view` (the window at this intake point): a root on the base, or
    /// stacked on an in-flight (or earlier-planned) candidate. This mirrors
    /// the fill loop's decision — dependency first, then stale-green stacking,
    /// then the disjoint-root rule — over a simulated window, so the event
    /// never claims a batch sits on a candidate it will not be built on.
    /// Batches the fill loop cannot reach yet (window full, every root slot
    /// taken below the stack gate, dependencies spread over several flights,
    /// a root deferred behind a green root) are counted, not named: their
    /// parents are decided when they launch, and the build events name them
    /// then. A would-be root under `root_stack_min_pass_percent` is likewise
    /// left undecided: whether it stacks depends on predicted pass and
    /// flight results at launch, which this snapshot cannot forecast
    /// without claiming a parent it may not get.
    fn describe_planned_batches(
        &self,
        batches: &VecDeque<Vec<i64>>,
        view: &IntakeView,
        held: usize,
    ) -> String {
        struct Sim {
            prs: Vec<i64>,
            tip: Option<String>,
            parent: String,
            rooted: bool,
            stacked: bool,
            counts_occupied: bool,
            green: bool,
        }
        enum Kind {
            Root,
            Stacked(Vec<i64>),
            Waiting,
            Undecided,
        }
        let base = lock(&self.base).clone();
        let root_on = if base.is_empty() {
            "root on the base".to_owned()
        } else {
            format!("root on {}", short(&base))
        };
        // Below the batch gate the fill loop launches singles whatever the
        // plan made of them.
        let expanded: Vec<Vec<i64>> = if view.wide_allowed {
            batches.iter().cloned().collect()
        } else {
            batches
                .iter()
                .flat_map(|batch| batch.iter().map(|pr| vec![*pr]))
                .collect()
        };
        let total = expanded.len();
        let plain = |batches: &[Vec<i64>]| {
            format!(
                "{} batch(es) planned: {}; {} held",
                total,
                batches
                    .iter()
                    .map(|prs| list(prs))
                    .collect::<Vec<_>>()
                    .join(" then "),
                held
            )
        };
        if total == 0 {
            return plain(&expanded);
        }
        let deps = lock(&self.deps).clone();
        let prioritized = |batch: &[i64]| -> bool {
            let report = lock(&self.report);
            let items = lock(&self.items);
            !batch.is_empty()
                && batch.iter().all(|pr| {
                    report
                        .plan
                        .items
                        .iter()
                        .any(|item| item.pr == *pr && item.prioritized)
                        || items.get(pr).is_some_and(|item| item.prioritized)
                })
        };
        let max_roots = self.config.roots.max(1);
        let mut sim: Vec<Sim> = view
            .flights
            .iter()
            .map(|flight| Sim {
                prs: flight.prs.clone(),
                tip: Some(flight.tip.clone()),
                parent: flight.parent.clone(),
                rooted: flight.rooted,
                stacked: flight.stacked,
                counts_occupied: flight.counts_occupied,
                green: flight.green,
            })
            .collect();
        let mut described: Vec<String> = Vec::new();
        let undecided = |from: usize, described: &mut Vec<String>| {
            for rest in &expanded[from..] {
                described.push(format!("{} (parent decided at launch)", list(rest)));
            }
        };
        'batches: for (index, prs) in expanded.iter().enumerate() {
            let occupied_now = sim.iter().filter(|f| f.counts_occupied).count();
            if occupied_now >= view.window {
                undecided(index, &mut described);
                break;
            }
            let roots_now = sim.iter().filter(|f| f.rooted && !f.stacked).count();
            // The stack head for a stale green: the stack top, or a rooted
            // flight on the current base (as in the fill loop).
            let stale_at = sim.iter().rposition(|flight| flight.stacked).or_else(|| {
                sim.iter()
                    .rposition(|flight| flight.rooted && flight.parent == base)
            });
            let stale_tip: Option<String> = stale_at.and_then(|at| sim[at].tip.clone());
            let front_stale = !view.stack_allowed
                && stale_tip
                    .as_deref()
                    .is_some_and(|tip| self.stale_green_stack(prs, tip).is_some());
            if !view.stack_allowed && !front_stale && !sim.is_empty() && roots_now >= max_roots {
                undecided(index, &mut described);
                break;
            }
            // Transitive `--after` dependencies, as the fill loop computes them.
            let mut wanted: BTreeSet<i64> = BTreeSet::new();
            let mut queue: Vec<i64> = prs.clone();
            while let Some(pr) = queue.pop() {
                if let Some(beneath) = deps.get(&pr) {
                    for dep in beneath {
                        if wanted.insert(*dep) {
                            queue.push(*dep);
                        }
                    }
                }
            }
            let dep_at: Vec<usize> = sim
                .iter()
                .enumerate()
                .filter(|(_, flight)| flight.prs.iter().any(|pr| wanted.contains(pr)))
                .map(|(at, _)| at)
                .collect();
            let kind = if dep_at.len() > 1 {
                Kind::Waiting
            } else if let [only] = dep_at.as_slice() {
                Kind::Stacked(sim[*only].prs.clone())
            } else {
                let in_flight: Vec<i64> = sim.iter().flat_map(|f| f.prs.iter().copied()).collect();
                let front_disjoint = self.batch_disjoint(prs, &in_flight);
                let rooted0 = !self.config.disable_disjoint_root
                    && (self.config.disjoint_root_min_red_percent == 0
                        || view.recent_red_rate.is_some_and(|rate| {
                            rate * 100.0 >= self.config.disjoint_root_min_red_percent as f64
                        }))
                    && !sim.is_empty()
                    && roots_now < max_roots
                    && front_disjoint
                    && (max_roots > 1 || (view.window >= 3 && occupied_now + 1 >= view.window));
                let stale_stack = if !view.stack_allowed {
                    stale_tip
                        .as_deref()
                        .and_then(|tip| self.stale_green_stack(prs, tip))
                } else {
                    None
                };
                let stale_rooted = stale_stack.is_some() && roots_now < max_roots && {
                    let head_prs: &[i64] = stale_at.map_or(&[], |at| sim[at].prs.as_slice());
                    prioritized(prs)
                        && !prioritized(head_prs)
                        && (head_prs.is_empty() || self.batch_disjoint(prs, head_prs))
                };
                if stale_rooted {
                    Kind::Root
                } else if stale_stack.is_some() {
                    match stale_at {
                        Some(at) => Kind::Stacked(sim[at].prs.clone()),
                        None => Kind::Root,
                    }
                } else if rooted0
                    && view.stack_allowed
                    && self.config.root_stack_min_pass_percent > 0
                {
                    // The fill loop may stack this root on a likely
                    // landing batch instead; launch will decide.
                    Kind::Undecided
                } else if rooted0 {
                    Kind::Root
                } else if let Some(later) = expanded[index + 1..]
                    .iter()
                    .find(|batch| batch.iter().any(|pr| wanted.contains(pr)))
                {
                    // The fill loop brings the dependency's batch forward and
                    // builds this one on it once it launches.
                    Kind::Stacked(later.clone())
                } else {
                    match sim.iter().rposition(|flight| flight.stacked) {
                        Some(top) => Kind::Stacked(sim[top].prs.clone()),
                        None => Kind::Root,
                    }
                }
            };
            match kind {
                Kind::Undecided => {
                    undecided(index, &mut described);
                    break 'batches;
                }
                Kind::Waiting => {
                    described.push(format!(
                        "{} (waiting for its dependencies to land)",
                        list(prs)
                    ));
                    undecided(index + 1, &mut described);
                    break 'batches;
                }
                Kind::Root => {
                    if let Some(green) = sim.iter().find(|flight| flight.rooted && flight.green) {
                        described.push(format!(
                            "{} (root on the base, waiting for green root {} to land first)",
                            list(prs),
                            list(&green.prs)
                        ));
                        undecided(index + 1, &mut described);
                        break 'batches;
                    }
                    described.push(format!("{} ({root_on})", list(prs)));
                    sim.push(Sim {
                        prs: prs.clone(),
                        tip: None,
                        parent: base.clone(),
                        rooted: true,
                        stacked: false,
                        counts_occupied: true,
                        green: false,
                    });
                }
                Kind::Stacked(parent_prs) => {
                    described.push(format!(
                        "{} (stacked on {}'s candidate)",
                        list(prs),
                        list(&parent_prs)
                    ));
                    sim.push(Sim {
                        prs: prs.clone(),
                        tip: None,
                        parent: String::new(),
                        rooted: false,
                        stacked: true,
                        counts_occupied: true,
                        green: false,
                    });
                }
            }
        }
        if described.is_empty() {
            return plain(&expanded);
        }
        format!(
            "{total} batch(es) planned: {}; {held} held",
            described.join(" then ")
        )
    }

    /// Hand `prs`, in order, to the background precheck worker, so that each verdict is usually
    /// kept by the time the change's batch is built (see [`crate::precheck::background`]).
    fn ask_background(&self, prs: impl IntoIterator<Item = i64>) {
        if self.simulating() || self.config.precheck.background.trim().is_empty() {
            return;
        }
        let base = lock(&self.base).clone();
        let heads: Vec<(i64, String, String)> = {
            let items = lock(&self.items);
            prs.into_iter()
                .filter_map(|pr| {
                    items
                        .get(&pr)
                        .map(|item| (pr, item.head_ref.clone(), item.head.clone()))
                })
                .collect()
        };
        for (pr, head_ref, head) in heads {
            crate::precheck::background(
                &self.state.root,
                &self.config,
                &self.git,
                pr,
                &head_ref,
                &head,
                &base,
            );
        }
    }

    /// `batches` with each change split off a red batch in this run (see [`Self::split_red`])
    /// in a batch of its own; the changes between two of them stay together, in order.
    fn isolate_solo(&self, batches: impl IntoIterator<Item = Vec<i64>>) -> VecDeque<Vec<i64>> {
        let solo = lock(&self.solo);
        let mut out = VecDeque::new();
        for batch in batches {
            let mut together: Vec<i64> = Vec::new();
            for pr in batch {
                if solo.contains(&pr) {
                    if !together.is_empty() {
                        out.push_back(std::mem::take(&mut together));
                    }
                    out.push_back(vec![pr]);
                } else {
                    together.push(pr);
                }
            }
            if !together.is_empty() {
                out.push_back(together);
            }
        }
        out
    }

    /// Record that each change `plan` batches depends on the changes in `carried` (in flight
    /// beneath it) it names with `--after` or is stacked on, so that ejecting one of those sets
    /// it aside instead of rebuilding it without them. Records nothing when an ancestry check
    /// fails.
    fn link_to_window(&self, plan: &Plan, carried: &BTreeSet<i64>) -> Result<(), String> {
        let items = lock(&self.items).clone();
        let mut links: Vec<(i64, i64)> = Vec::new();
        for pr in plan.batches.iter().flat_map(|batch| batch.prs.iter()) {
            let Some(item) = items.get(pr) else {
                continue;
            };
            for beneath in carried {
                let stacked = match items.get(beneath) {
                    Some(under) if !under.head.is_empty() && !item.head.is_empty() => {
                        self.git.is_ancestor(&under.head, &item.head)?
                    }
                    _ => false,
                };
                if item.after.contains(beneath) || stacked {
                    links.push((*pr, *beneath));
                }
            }
        }
        let mut deps = lock(&self.deps);
        for (pr, beneath) in links {
            deps.entry(pr).or_default().insert(beneath);
        }
        Ok(())
    }

    fn dry_run(&self, pending: &mut VecDeque<Vec<i64>>) -> Result<String, String> {
        let mut started = 0;
        while let Some(prs) = pending.pop_front() {
            if self.options.max_batches > 0 && started >= self.options.max_batches {
                break;
            }
            let parent = self.current_base()?;
            let candidate = self.build_and_eject(&parent, &prs, pending, "")?;
            if candidate.prs.is_empty() {
                continue;
            }
            started += 1;
            let chosen = self.select(&candidate.tip, &candidate.parent)?;
            self.event(
                "dry-run",
                &format!(
                    "would validate {} at {} with {} ({}), then land",
                    list(&candidate.prs),
                    short(&candidate.tip),
                    chosen.selection.summary(),
                    chosen.policy
                ),
            );
            lock(&self.report).would_validate.push(WouldValidate {
                prs: candidate.prs.clone(),
                commit: candidate.tip.clone(),
                selection: chosen.selection,
                policy: chosen.policy,
            });
            *lock(&self.simulated) = Some(candidate.tip.clone());
            *lock(&self.base) = candidate.tip;
        }
        Ok(String::new())
    }

    /// The rolling speculative window. `pending` holds only the first
    /// batch at entry; `continuation` finishes the plan on a background
    /// thread in this scope, and the loop joins it the first time it
    /// needs a later batch, so the first validation never waits for the
    /// full pairwise probe.
    fn pipeline(
        &self,
        pending: &mut VecDeque<Vec<i64>>,
        continuation: ops::PlanContinuation,
        max_batch: usize,
    ) -> Result<String, String> {
        let poll = self.options.intake_poll.unwrap_or(INTAKE_POLL);
        let mut window = self.width.min(self.max_window);
        let mut flights: VecDeque<Flight> = VecDeque::new();
        std::thread::scope(|scope| {
            let mut plan_join = Some(scope.spawn(move || continuation.finish()));
            let (tx, rx) = mpsc::channel::<(u64, JobResult)>();
            let mut next_id = 0u64;
            let mut started = 0usize;
            let mut started_prs: BTreeSet<i64> = BTreeSet::new();
            let mut full_loaded = false;
            let mut deferred_this_run: BTreeSet<i64> = BTreeSet::new();
            let mut refused_stop = String::new();
            // A new root's base choice deferred while another root is green
            // but not yet landed: when the defer began, and for which green
            // root (see the fill loop). Bounded at 60 s.
            let mut root_defer: Option<(Instant, Vec<i64>)> = None;
            // A held head's stop reason, kept while disjoint roots behind it
            // finish landing in this same run (see the Deferred arm below).
            let mut held_stop = String::new();
            // Historical per-change green rates, for value-ordered aborts.
            let rates = if self.config.value_ordering {
                crate::decisions::change_rates(&self.state.root)
            } else {
                None
            };
            // Per-change predicted pass probabilities: the trained model
            // when present, else the historical rates. Shared by the EV
            // context and the disjoint-root likely-landing check; building
            // it enables neither one's scheduling on its own.
            let predicted_p = || {
                let model = crate::predict::load(&self.state.root);
                let mut p: BTreeMap<i64, f64> = BTreeMap::new();
                if let Some(model) = &model {
                    for (pr, vector) in crate::predict::latest_vectors(&self.state.root) {
                        p.insert(pr, model.predict_raw(&vector));
                    }
                }
                if p.is_empty() {
                    if let Some((global, per)) = crate::decisions::change_rates(&self.state.root) {
                        for (pr, rate) in per {
                            p.insert(pr, rate);
                        }
                        let _ = global;
                    }
                }
                (model, p)
            };
            // Expected-value context (Config::ev_planner); solo cost is the
            // median decided width-1 wall. Stable for the run.
            let ev: Option<(Option<crate::predict::Model>, BTreeMap<i64, f64>, f64)> =
                if self.config.ev_planner {
                    let (model, p) = predicted_p();
                    let mut walls: Vec<f64> = crate::predict::read_decisions(&self.state.root)
                        .unwrap_or_default()
                        .iter()
                        .filter(|d| d.width == 1 && (d.outcome == "green" || d.outcome == "red"))
                        .map(|d| d.cost.wall_s)
                        .collect();
                    walls.sort_by(f64::total_cmp);
                    let solo = walls
                        .get(walls.len() / 2)
                        .copied()
                        .unwrap_or(1500.0)
                        .max(1.0);
                    Some((model, p, solo))
                } else {
                    None
                };
            // Likely-landing estimates for the disjoint-root choice
            // (`Config::root_stack_min_pass_percent`): reuse the EV context
            // when it exists, else build the same map for this check only.
            let root_stack_p: Option<(Option<crate::predict::Model>, BTreeMap<i64, f64>)> =
                if self.config.root_stack_min_pass_percent > 0 {
                    Some(match &ev {
                        Some((model, p, _)) => (model.clone(), p.clone()),
                        None => predicted_p(),
                    })
                } else {
                    None
                };
            // Recent red rate for the optional disjoint-root gate (see
            // `Config::disjoint_root_min_red_percent`); decision records are only
            // appended at the end of a run, so this is stable for the run.
            let recent_red_rate = if self.config.disjoint_root_min_red_percent > 0 {
                crate::decisions::recent_red_rate(&self.state.root, 20)
            } else {
                None
            };
            // Recent pass rate for the stack/batch gates (see
            // `Config::stack_min_pass_percent`): the green share of the
            // same last-20 window. No decided history is no evidence the
            // rate clears a gate, so it does not.
            let recent_pass_percent = if self.config.stack_min_pass_percent > 0
                || self.config.batch_min_pass_percent > 0
            {
                crate::decisions::recent_red_rate(&self.state.root, 20)
                    .map(|red| (1.0 - red) * 100.0)
            } else {
                None
            };
            let stack_allowed = self.config.stack_min_pass_percent == 0
                || recent_pass_percent
                    .is_some_and(|pass| pass >= self.config.stack_min_pass_percent as f64);
            let wide_allowed = self.config.batch_min_pass_percent == 0
                || recent_pass_percent
                    .is_some_and(|pass| pass >= self.config.batch_min_pass_percent as f64);
            // Start culprit-search probes as ordinary window flights for the
            // red batch `red_id`: they validate (on donors, when offloaded)
            // while the run loop goes on, and their results resume the batch.
            let start_probes =
                |flights: &mut VecDeque<Flight>, next_id: &mut u64, red_id: u64, jobs: Vec<Job>| {
                    for job in jobs {
                        let id = *next_id;
                        *next_id += 1;
                        let tx = tx.clone();
                        let cancel = Arc::new(AtomicBool::new(false));
                        let flag = Arc::clone(&cancel);
                        let candidate = Candidate {
                            prs: job.prs.clone(),
                            parent: job.parent.clone(),
                            base: job.base.clone(),
                            tip: job.commit.clone(),
                            prefixes: Vec::new(),
                        };
                        let chosen = Chosen {
                            selection: job.selection.clone(),
                            policy: job.policy.clone(),
                            extra: job.extra.clone(),
                        };
                        scope.spawn(move || {
                            let _ = tx.send((id, self.validate_one(job, &flag)));
                        });
                        flights.push_back(Flight {
                            id,
                            candidate,
                            chosen,
                            cancel,
                            result: None,
                            stacked: false,
                            rooted: false,
                            jumped_over: BTreeSet::new(),
                            speculation: None,
                            retries: 0,
                            head_round: false,
                            probe_for: Some(red_id),
                            red_work: None,
                            red_outcome: None,
                        });
                    }
                };
            let result = (|| -> Result<String, String> {
                loop {
                    // A landing since the last iteration (a head decided below,
                    // or a ruling taken in with intake) moves the base off a
                    // rooted batch's parent: cancel it now, before the window
                    // is filled, so its slot and changes are reused at once.
                    self.cancel_stale_stacked(&mut flights, &rx, pending);
                    self.cancel_stale_rooted(&mut flights, &rx, pending);
                    // A batch whose change was withdrawn while it validated
                    // leaves the window at once: the roots that jumped over
                    // it are decidable from here, as with a held item.
                    self.drop_withdrawn_flights(&mut flights, pending);
                    // A root left decidable by the last decisions, with
                    // nothing it jumped over landed, heads the stack from
                    // here: intake plans and refills build on its tip.
                    self.promote_decidable_roots(&mut flights);
                    self.publish_window(
                        flights
                            .iter()
                            .filter(|flight| flight.probe_for.is_none())
                            .map(|flight| flight.candidate.prs.clone())
                            .collect(),
                    );
                    // Need the completed plan before a later batch can be
                    // built. Joining here is where planning overlaps
                    // execution: any batch already in flight keeps
                    // validating on its own thread while this thread
                    // waits for the remaining pairwise probes.
                    // A drain starts no new batch: the batches in flight finish, and the run
                    // ends once they are decided.
                    let want_more = (self.options.max_batches == 0
                        || started < self.options.max_batches)
                        && !self.draining();
                    if pending.is_empty() && !full_loaded && want_more {
                        let handle = plan_join
                            .take()
                            .ok_or_else(|| "planning thread already joined".to_owned())?;
                        let full = handle
                            .join()
                            .map_err(|_| "planning thread panicked".to_owned())??;
                        self.adopt_completed(&full, &started_prs, pending)?;
                        full_loaded = true;
                    }
                    // Requests recorded while this run holds the queue: when a slot is free and
                    // the run goes on (a batch in flight, or batches still to start), take them
                    // in now instead of at the end of the run. The changes this run has not
                    // started are planned again on top of the last batch in flight, so a new
                    // change can fill the free slot and a prioritized one goes before batches
                    // not started yet. Past the intake window the same round runs
                    // once more when exactly one batch is left in flight (#1087).
                    // A waiting prioritization also opens the round with a full
                    // window (#1104): it starts no batch, it only reorders the
                    // pending plan, like the value-ordering planners above.
                    if full_loaded
                        && want_more
                        && (occupied(&flights) < window
                            || self.config.value_ordering
                            || self.config.ev_planner
                            || !crate::intake::pending_priorities(self.state).is_empty())
                        && (!flights.is_empty() || !pending.is_empty())
                        && (self.takes_intake() || self.late_intake_round(flights.len()))
                    {
                        // In flight or set aside; a change a red batch sent back to `pending`
                        // is planned again with the rest, and a held change its owner retries
                        // is released (see `take_intake`).
                        let mut busy: BTreeSet<i64> = flights
                            .iter()
                            .flat_map(|flight| flight.candidate.prs.iter().copied())
                            .collect();
                        busy.extend(lock(&self.excluded).iter().copied());
                        busy.extend(deferred_this_run.iter().copied());
                        for pr in self.retried_holds() {
                            busy.remove(&pr);
                        }
                        let in_flight: BTreeSet<i64> = flights
                            .iter()
                            .flat_map(|flight| flight.candidate.prs.iter().copied())
                            .collect();
                        if crate::intake::has_pending_except(self.state, &busy)
                            || self.intake_unblocks(&busy, &in_flight)
                        {
                            if !self.takes_intake() {
                                *lock(&self.late_intake_taken) = true;
                                self.event(
                                    "intake",
                                    "past the intake window with one batch left in flight; \
                                     taking recorded requests in once more",
                                );
                            }
                            let tip = match stack_top(&flights) {
                                Some(last) => last.candidate.tip.clone(),
                                None => self.current_base()?,
                            };
                            self.take_intake(
                                &tip,
                                &busy,
                                &in_flight,
                                max_batch,
                                pending,
                                &intake_view(
                                    &flights,
                                    window,
                                    stack_allowed,
                                    wide_allowed,
                                    recent_red_rate,
                                ),
                            )?;
                            // A ruling taken in just now is acted on at once, not at the end
                            // of the run, when other batches may have moved the base.
                            let rulings = self.accepted_rulings(&busy);
                            if !rulings.is_empty() {
                                if let Some(stop) =
                                    self.act_on_rulings(rulings, &mut flights, &rx, pending)?
                                {
                                    return Ok(stop);
                                }
                                // What went back to the queue, and what a landing cancelled in
                                // flight, is planned again on top of what is still in flight.
                                let mut busy: BTreeSet<i64> = flights
                                    .iter()
                                    .flat_map(|flight| flight.candidate.prs.iter().copied())
                                    .collect();
                                busy.extend(lock(&self.excluded).iter().copied());
                                busy.extend(deferred_this_run.iter().copied());
                                let tip = match stack_top(&flights) {
                                    Some(last) => last.candidate.tip.clone(),
                                    None => self.current_base()?,
                                };
                                if let Err(error) = self.plan_intake(
                                    &tip,
                                    &busy,
                                    max_batch,
                                    pending,
                                    &intake_view(
                                        &flights,
                                        window,
                                        stack_allowed,
                                        wide_allowed,
                                        recent_red_rate,
                                    ),
                                ) {
                                    self.event(
                                        "plan-intake",
                                        &format!(
                                            "cannot plan against {}: {error}; the changes wait \
                                             for the next run",
                                            short(&tip)
                                        ),
                                    );
                                }
                            }
                        }
                    }
                    // Value-ordered abort: a waiting batch with a better historical
                    // green rate than the deepest in-flight batch takes its slot; the
                    // aborted batch is replanned later in this run.
                    if let Some((global, per)) = &rates {
                        if occupied(&flights) >= window && !pending.is_empty() {
                            let rate = |prs: &[i64]| -> f64 {
                                prs.iter()
                                    .map(|pr| per.get(pr).copied().unwrap_or(*global))
                                    .sum::<f64>()
                                    / prs.len().max(1) as f64
                            };
                            if let Some(index) = flights
                                .iter()
                                .rposition(|flight| flight.stacked && flight.result.is_none())
                            {
                                let deepest = &flights[index].candidate.prs;
                                if rate(&pending[0]) > rate(deepest) {
                                    let flight = flights.remove(index).unwrap();
                                    flight.cancel.store(true, Ordering::Relaxed);
                                    let mut waiting = flight.result.is_none();
                                    while waiting {
                                        match rx.recv() {
                                            Ok((id, result)) => {
                                                if id == flight.id {
                                                    waiting = false;
                                                } else if let Some(other) =
                                                    flights.iter_mut().find(|f| f.id == id)
                                                {
                                                    other.result = Some(result);
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                    self.event(
                                        "value-abort",
                                        &format!(
                                            "{} aborted (rate {:.2}) for {} (rate {:.2}); replanned later",
                                            list(&flight.candidate.prs),
                                            rate(&flight.candidate.prs),
                                            list(&pending[0]),
                                            rate(&pending[0])
                                        ),
                                    );
                                    pending.push_back(flight.candidate.prs);
                                }
                            }
                        }
                    }
                    // Expected-value ordering and abort (Config::ev_planner):
                    // pending batches sort by value (expected landed per
                    // validate-hour, rationale in the report), and the
                    // lowest-value in-flight build loses its slot to a
                    // strictly better queued build.
                    if let Some((model, p, solo)) = &ev {
                        let value = |prs: &[i64], rooted: bool| {
                            crate::plan_ev::value_of(prs, rooted, 1.0, p, model.as_ref(), *solo)
                        };
                        if pending.len() > 1 {
                            let mut ordered: Vec<Vec<i64>> = pending.iter().cloned().collect();
                            ordered.sort_by(|a, b| {
                                value(b, true)
                                    .value
                                    .partial_cmp(&value(a, true).value)
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            });
                            if ordered != pending.iter().cloned().collect::<Vec<_>>() {
                                self.event(
                                    "ev-plan",
                                    &ordered
                                        .iter()
                                        .map(|prs| value(prs, true).rationale)
                                        .collect::<Vec<_>>()
                                        .join("; "),
                                );
                                *pending = ordered.into_iter().collect();
                            }
                        }
                        if occupied(&flights) >= window && !pending.is_empty() {
                            let inflight: Vec<f64> = flights
                                .iter()
                                .map(|f| value(&f.candidate.prs, f.rooted).value)
                                .collect();
                            let best = value(&pending[0], true);
                            if let Some(index) = crate::plan_ev::should_abort(&inflight, best.value)
                            {
                                if flights[index].result.is_none() {
                                    let flight = flights.remove(index).unwrap();
                                    flight.cancel.store(true, Ordering::Relaxed);
                                    let mut waiting = flight.result.is_none();
                                    while waiting {
                                        match rx.recv() {
                                            Ok((id, result)) => {
                                                if id == flight.id {
                                                    waiting = false;
                                                } else if let Some(other) =
                                                    flights.iter_mut().find(|f| f.id == id)
                                                {
                                                    other.result = Some(result);
                                                }
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                    self.event(
                                        "ev-abort",
                                        &format!(
                                            "{} aborted for {}; replanned later",
                                            value(&flight.candidate.prs, flight.rooted).rationale,
                                            best.rationale
                                        ),
                                    );
                                    pending.push_back(flight.candidate.prs);
                                }
                            }
                        }
                    }
                    // A root that became decidable in this iteration (a
                    // value-ordered abort, say) heads the stack for the refill.
                    self.promote_decidable_roots(&mut flights);
                    // Fill the window, each new batch on top of the last one in flight that is
                    // not red. One slot may instead take a batch built on the base itself,
                    // disjoint from everything in flight (a second root), so one red
                    // stack cannot take the whole window down with it.
                    while occupied(&flights) < window
                        && !pending.is_empty()
                        && (self.options.max_batches == 0 || started < self.options.max_batches)
                        && !self.draining()
                    {
                        crate::interrupt::check("building the next batch")?;
                        // A stale green (green on the previous base,
                        // disjoint from what landed since) stacks even
                        // below the gate: it does not wait for a root slot.
                        // Its stack head is the stack top, or a rooted
                        // flight on the current base that will land first.
                        let stale_tip = |flights: &VecDeque<Flight>| -> Option<String> {
                            stack_top(flights)
                                .map(|top| top.candidate.tip.clone())
                                .or_else(|| {
                                    let base = lock(&self.base).clone();
                                    flights
                                        .iter()
                                        .rev()
                                        .find(|flight| {
                                            flight.rooted && flight.candidate.parent == base
                                        })
                                        .map(|flight| flight.candidate.tip.clone())
                                })
                        };
                        let front_stale = !stack_allowed
                            && stale_tip(&flights).is_some_and(|tip| {
                                pending
                                    .front()
                                    .is_some_and(|prs| self.stale_green_stack(prs, &tip).is_some())
                            });
                        // Below the stack pass-rate gate, with every root
                        // slot taken, a new batch waits for a flight to
                        // finish instead of building on the stack top.
                        if !stack_allowed
                            && !front_stale
                            && !flights.is_empty()
                            && flights
                                .iter()
                                .filter(|flight| flight.rooted && !flight.stacked)
                                .count()
                                >= self.config.roots.max(1)
                        {
                            break;
                        }
                        // The disjoint root takes the window's last slot (window of
                        // at least 3): the front batch, when it is disjoint from
                        // everything in flight, validates on the base itself instead
                        // of on the deepest stacked candidate.
                        let max_roots = self.config.roots.max(1);
                        let roots_in_flight = flights
                            .iter()
                            .filter(|flight| flight.rooted && !flight.stacked)
                            .count();
                        let front_disjoint = pending.front().is_some_and(|prs| {
                            let in_flight: Vec<i64> = flights
                                .iter()
                                .flat_map(|flight| flight.candidate.prs.iter().copied())
                                .collect();
                            self.batch_disjoint(prs, &in_flight)
                        });
                        // Below the stack pass-rate gate a batch is built
                        // on the base (a root) instead of on the stack top,
                        // whenever a root slot is free; with the default
                        // roots=1 that is today's last-slot root exactly.
                        let rooted = !self.config.disable_disjoint_root
                            && (self.config.disjoint_root_min_red_percent == 0
                                || recent_red_rate.is_some_and(|rate| {
                                    rate * 100.0 >= self.config.disjoint_root_min_red_percent as f64
                                }))
                            && !flights.is_empty()
                            && roots_in_flight < max_roots
                            && front_disjoint
                            && (max_roots > 1 || (window >= 3 && occupied(&flights) + 1 >= window));
                        let mut prs = pending.pop_front().unwrap_or_default();
                        // `--after` is a composition dependency, not only a
                        // landing order: this batch must be built on its
                        // dependency's candidate, or wait for it. Find the
                        // flight carrying a (transitive) dependency.
                        let wanted: BTreeSet<i64> = {
                            let deps = lock(&self.deps).clone();
                            let mut wanted: BTreeSet<i64> = BTreeSet::new();
                            let mut queue: Vec<i64> = prs.clone();
                            while let Some(pr) = queue.pop() {
                                if let Some(beneath) = deps.get(&pr) {
                                    for dep in beneath {
                                        if wanted.insert(*dep) {
                                            queue.push(*dep);
                                        }
                                    }
                                }
                            }
                            wanted
                        };
                        let dep_flights: Vec<usize> = flights
                            .iter()
                            .enumerate()
                            .filter(|(_, flight)| {
                                flight.candidate.prs.iter().any(|pr| wanted.contains(pr))
                            })
                            .map(|(index, _)| index)
                            .collect();
                        let dep_tip: Option<String> = match dep_flights.as_slice() {
                            [only] => Some(flights[*only].candidate.tip.clone()),
                            [] => None,
                            // Dependencies in more than one flight cannot
                            // share one parent yet: wait for one to land.
                            _ => {
                                pending.push_front(prs);
                                break;
                            }
                        };
                        // A dependency that is still queued (held for a
                        // ruling included) but neither in flight, pending,
                        // nor landed must not be rooted around (#1272
                        // held-dependent-after): wait for it instead of
                        // validating this batch on the base without it.
                        let dep_waiting = dep_tip.is_none()
                            && wanted.iter().any(|dep| {
                                !prs.contains(dep)
                                    && lock(&self.items)
                                        .get(dep)
                                        .is_some_and(|item| item.status == ItemStatus::Queued)
                            });
                        if dep_waiting {
                            pending.push_front(prs);
                            break;
                        }
                        if dep_tip.is_none() {
                            // No dependency in flight: if its batch is
                            // still pending (a discard requeue can scramble
                            // the planner's order), bring that batch to the
                            // front and start it first. (A landed dependency
                            // is in the base; an ejected one drops this
                            // batch through the planner.)
                            let dep_batch = pending.iter().position(|batch| {
                                batch
                                    .iter()
                                    .any(|pr| wanted.contains(pr) && !prs.contains(pr))
                            });
                            if let Some(position) = dep_batch {
                                let batch = pending.remove(position).expect("positioned batch");
                                pending.push_front(prs);
                                pending.push_front(batch);
                                break;
                            }
                        }
                        // A stale green stacks on the stack head even
                        // below the gate (its previous green, disjointness
                        // and a clean merge were just checked); a fresh
                        // candidate still waits for the gate.
                        let stale_tip = stack_top(&flights)
                            .map(|top| top.candidate.tip.clone())
                            .or_else(|| {
                                let base = lock(&self.base).clone();
                                flights
                                    .iter()
                                    .rev()
                                    .find(|flight| flight.rooted && flight.candidate.parent == base)
                                    .map(|flight| flight.candidate.tip.clone())
                            });
                        let stale_stack = if !stack_allowed && dep_tip.is_none() {
                            stale_tip
                                .as_ref()
                                .and_then(|tip| self.stale_green_stack(&prs, tip))
                        } else {
                            None
                        };
                        // A prioritized stale green disjoint from the stack
                        // head never stacks under a non-prioritized head: it
                        // rebuilds as its own root on the base instead.
                        let stale_root_green_base: Option<String> = stale_stack
                            .as_ref()
                            .map(|(green_base, _)| green_base.clone());
                        let stale_rooted = stale_stack.is_some()
                            && dep_tip.is_none()
                            && roots_in_flight < max_roots
                            && {
                                // The head the stale green would stack on:
                                // the flight whose tip it was checked
                                // against (stack top or rooted fallback).
                                let head_prs: Vec<i64> = stale_tip
                                    .as_ref()
                                    .and_then(|tip| {
                                        flights.iter().find(|flight| &flight.candidate.tip == tip)
                                    })
                                    .map(|flight| flight.candidate.prs.clone())
                                    .unwrap_or_default();
                                let (batch_prioritized, head_prioritized) = {
                                    let report = lock(&self.report);
                                    let items = lock(&self.items);
                                    let prioritized =
                                        |batch: &[i64]| {
                                            !batch.is_empty()
                                                && batch.iter().all(|pr| {
                                                    report.plan.items.iter().any(|item| {
                                                        item.pr == *pr && item.prioritized
                                                    }) || items
                                                        .get(pr)
                                                        .is_some_and(|item| item.prioritized)
                                                })
                                        };
                                    (prioritized(&prs), prioritized(&head_prs))
                                };
                                batch_prioritized
                                    && !head_prioritized
                                    && (head_prs.is_empty() || self.batch_disjoint(&prs, &head_prs))
                            };
                        let stale_stack = if stale_rooted { None } else { stale_stack };
                        let mut rooted = dep_tip.is_none()
                            && (stale_rooted || (stale_stack.is_none() && rooted));
                        // Speculative stacking (the default): a would-be root
                        // validates stacked on the candidates ahead of it, so a
                        // landing ahead no longer cancels it. Only the
                        // prioritized stale-green root exception still roots.
                        if self.config.speculative_stacking && !stale_rooted {
                            rooted = false;
                        }
                        // A root that jumps over a batch likely to land
                        // first stacks on it instead, when configured
                        // (`root_stack_min_pass_percent`): its green would
                        // otherwise be discarded the moment that batch
                        // lands and moves the base (#1071
                        // disjoint-root-stacking). Encoded below as an
                        // ordinary stacked flight, never a root on a
                        // non-base parent.
                        let mut root_stacked: Option<LikelyStack> = None;
                        if rooted && stack_allowed && stale_stack.is_none() && !stale_rooted {
                            if let Some((model, p)) = &root_stack_p {
                                let prioritized_of = |batch: &[i64]| {
                                    let report = lock(&self.report);
                                    let items = lock(&self.items);
                                    !batch.is_empty()
                                        && batch.iter().all(|pr| {
                                            report
                                                .plan
                                                .items
                                                .iter()
                                                .any(|item| item.pr == *pr && item.prioritized)
                                                || items
                                                    .get(pr)
                                                    .is_some_and(|item| item.prioritized)
                                        })
                                };
                                // The likely test judges the batch the
                                // new build would depend on (#1127): the
                                // stack top alone when one exists, so a
                                // likely root outside the stack never
                                // justifies stacking on an unjudged top;
                                // with no stack top, any likely flight
                                // may justify it, under the guard below.
                                let judged: Vec<&Flight> = match stack_top(&flights) {
                                    Some(top) => vec![top],
                                    None => flights
                                        .iter()
                                        .filter(|f| f.probe_for.is_none() && f.red_work.is_none())
                                        .collect(),
                                };
                                for flight in judged {
                                    // A batch already known not green is
                                    // never likely to land, whatever its
                                    // priority or predicted pass said.
                                    let known_not_green = flight.red_outcome.is_some()
                                        || matches!(flight.result, Some(Err(_)))
                                        || matches!(
                                            flight.result,
                                            Some(Ok((_, ref ran))) if !ran.green()
                                        );
                                    if known_not_green {
                                        continue;
                                    }
                                    let already_green =
                                        flight.result.as_ref().is_some_and(|result| {
                                            result.as_ref().is_ok_and(|(_, ran)| ran.green())
                                        });
                                    let p_pass = crate::plan_ev::batch_p_pass(
                                        &flight.candidate.prs,
                                        p,
                                        model.as_ref(),
                                    );
                                    if let Some(reason) = crate::plan_ev::likely_landing_reason(
                                        p_pass,
                                        prioritized_of(&flight.candidate.prs),
                                        already_green,
                                        self.config.root_stack_min_pass_percent,
                                    ) {
                                        // With a stack top, `flight` is
                                        // that top: the likely batch and
                                        // the parent are the same batch.
                                        // With none, only stack on a likely
                                        // root still on the current base
                                        // (the stale-tip guard), never on a
                                        // cut-out or stale tip.
                                        let (tip, parent_prs) = match stack_top(&flights) {
                                            Some(top) => (
                                                top.candidate.tip.clone(),
                                                top.candidate.prs.clone(),
                                            ),
                                            None if flight.rooted
                                                && flight.candidate.parent
                                                    == lock(&self.base).clone() =>
                                            {
                                                (
                                                    flight.candidate.tip.clone(),
                                                    flight.candidate.prs.clone(),
                                                )
                                            }
                                            None => continue,
                                        };
                                        root_stacked = Some(LikelyStack {
                                            tip,
                                            parent_prs,
                                            likely_prs: flight.candidate.prs.clone(),
                                            reason,
                                            p_pass,
                                        });
                                        break;
                                    }
                                }
                            }
                        }
                        if root_stacked.is_some() {
                            rooted = false;
                        }
                        // A new root built on the base now goes stale the
                        // moment another root that is already green lands:
                        // its whole validation is thrown away and rebuilt.
                        // When such a green root is in flight but not yet
                        // landed, defer this root's base choice until the
                        // pending landing completes — bounded at 60 s, then
                        // fall back to building on the current base as
                        // before (option (b); stacking on the green tip was
                        // not chosen: that candidate may itself go stale,
                        // and its stacked dependants then rebuild anyway).
                        if rooted {
                            let green_pending: Option<Vec<i64>> = flights
                                .iter()
                                .filter(|flight| flight.rooted)
                                .find(|flight| {
                                    flight.result.as_ref().is_some_and(|result| {
                                        result.as_ref().is_ok_and(|(_, ran)| ran.green())
                                    })
                                })
                                .map(|flight| flight.candidate.prs.clone());
                            match green_pending {
                                Some(green_prs) => {
                                    let deferring = match &root_defer {
                                        None => {
                                            root_defer = Some((Instant::now(), green_prs.clone()));
                                            self.event(
                                                "root-near-landing",
                                                &format!(
                                                    "planning {} as a root on the current base \
                                                     waits for green root {} to land first \
                                                     (up to 60s); its base choice is deferred",
                                                    list(&prs),
                                                    list(&green_prs)
                                                ),
                                            );
                                            true
                                        }
                                        Some((since, _))
                                            if since.elapsed() < Duration::from_secs(60) =>
                                        {
                                            true
                                        }
                                        Some(_) => false,
                                    };
                                    if deferring {
                                        // Put the batch back and let the
                                        // loop reach its decision phase.
                                        pending.push_front(prs);
                                        break;
                                    }
                                    self.event(
                                        "root-near-landing",
                                        &format!(
                                            "green root {} still unlanded after 60s; building \
                                             {} as a root on the current base as before",
                                            list(&green_prs),
                                            list(&prs)
                                        ),
                                    );
                                    root_defer = None;
                                }
                                None => root_defer = None,
                            }
                        }
                        // Below the batch pass-rate gate, batches are one
                        // change wide whatever the plan made of them: the
                        // rest go back to the front as singles, in order.
                        if !wide_allowed && prs.len() > 1 {
                            let rest: Vec<i64> = prs.split_off(1);
                            for pr in rest.into_iter().rev() {
                                pending.push_front(vec![pr]);
                            }
                        }
                        let parent = if let Some(tip) = &dep_tip {
                            tip.clone()
                        } else if let Some(likely) = &root_stacked {
                            likely.tip.clone()
                        } else if stale_stack.is_some() {
                            stale_tip.clone().unwrap_or_default()
                        } else if rooted {
                            let base = self.current_base()?;
                            *lock(&self.base) = base.clone();
                            base
                        } else {
                            match stack_top(&flights) {
                                Some(flight) => flight.candidate.tip.clone(),
                                None => {
                                    let base = self.current_base()?;
                                    *lock(&self.base) = base.clone();
                                    base
                                }
                            }
                        };
                        started_prs.extend(prs.iter().copied());
                        let mut candidate = self.build_and_eject(&parent, &prs, pending, "")?;
                        if candidate.prs.is_empty() {
                            continue;
                        }
                        // MQ_BASE is the base this batch was planned on
                        // (#1111): its parent for a root, else the base
                        // recorded on the flight it stacks on. Combining
                        // set it to the parent; a stacked batch inherits
                        // the stack's bottom instead.
                        if let Some(below) =
                            flights.iter().find(|flight| flight.candidate.tip == parent)
                        {
                            candidate.base.clone_from(&below.candidate.base);
                        }
                        self.clear_stale_greens(&candidate.prs);
                        if let Some((green_base, landed_since)) = &stale_stack {
                            self.event(
                                "stale-green-stacked",
                                &format!(
                                    "{} was green at {}; stacked on {} after checking against landed {}",
                                    list(&candidate.prs),
                                    short(green_base),
                                    short(&parent),
                                    list(landed_since)
                                ),
                            );
                        }
                        if stale_rooted {
                            self.event(
                                "stale-green-rooted",
                                &format!(
                                    "{} was green at {}; prioritized and disjoint from the \
                                     stack head, so it rebuilds as its own root on {}",
                                    list(&candidate.prs),
                                    short(stale_root_green_base.as_deref().unwrap_or_default()),
                                    short(&parent)
                                ),
                            );
                        }
                        let chosen = self.select_peripheral(
                            &candidate.tip,
                            &candidate.parent,
                            self.all_peripheral(&candidate.prs),
                        )?;
                        let cancel = Arc::new(AtomicBool::new(false));
                        let speculation = Some(Speculation {
                            depth: if rooted { 1 } else { occupied(&flights) + 1 },
                            window,
                        });
                        let job = batch_job(
                            &candidate,
                            &chosen,
                            speculation,
                            self.all_peripheral(&prs),
                            rooted,
                        );
                        let id = next_id;
                        next_id += 1;
                        let tx = tx.clone();
                        let flag = Arc::clone(&cancel);
                        scope.spawn(move || {
                            let _ = tx.send((id, self.validate_one(job, &flag)));
                        });
                        if let Some(likely) = &root_stacked {
                            self.event(
                                "disjoint-root-stacked",
                                &format!(
                                    "{} stacks on {} (likely to land first: {} - {}, \
                                     predicted pass {:.2}) instead of rooting on the \
                                     base it is likely to move",
                                    list(&candidate.prs),
                                    list(&likely.parent_prs),
                                    list(&likely.likely_prs),
                                    likely.reason,
                                    likely.p_pass
                                ),
                            );
                        }
                        if rooted {
                            self.event(
                                "disjoint-root",
                                &format!(
                                    "{} validates on the base itself, disjoint from {}",
                                    list(&candidate.prs),
                                    list(
                                        &flights
                                            .iter()
                                            .flat_map(|f| f.candidate.prs.iter().copied())
                                            .collect::<Vec<_>>()
                                    )
                                ),
                            );
                        }
                        flights.push_back(Flight {
                            id,
                            candidate,
                            chosen,
                            cancel,
                            result: None,
                            stacked: !rooted,
                            rooted,
                            jumped_over: if rooted {
                                flights.iter().map(|flight| flight.id).collect()
                            } else {
                                BTreeSet::new()
                            },
                            speculation,
                            retries: 0,
                            head_round: false,
                            probe_for: None,
                            red_work: None,
                            red_outcome: None,
                        });
                        started += 1;
                        lock(&self.report).windows.push(window);
                        self.update_claim_order(
                            flights
                                .iter()
                                .filter(|flight| flight.probe_for.is_none())
                                .map(|flight| flight.candidate.prs.clone())
                                .chain(pending.iter().cloned())
                                .collect(),
                            &flights
                                .iter()
                                .filter(|flight| flight.probe_for.is_none())
                                .map(|flight| flight.candidate.tip.clone())
                                .collect::<Vec<_>>(),
                        );
                        self.publish_window(
                            flights
                                .iter()
                                .filter(|flight| flight.probe_for.is_none())
                                .map(|flight| flight.candidate.prs.clone())
                                .collect(),
                        );
                    }
                    // The window still has room but only the first batch
                    // was at hand: finish the plan now (the batches in
                    // flight keep validating meanwhile) and fill the
                    // window from it before waiting for any result. This
                    // is what keeps speculation concurrent.
                    let want_more = (self.options.max_batches == 0
                        || started < self.options.max_batches)
                        && !self.draining();
                    if occupied(&flights) < window
                        && pending.is_empty()
                        && !full_loaded
                        && want_more
                    {
                        let handle = plan_join
                            .take()
                            .ok_or_else(|| "planning thread already joined".to_owned())?;
                        let full = handle
                            .join()
                            .map_err(|_| "planning thread panicked".to_owned())??;
                        self.adopt_completed(&full, &started_prs, pending)?;
                        full_loaded = true;
                        continue;
                    }
                    if flights.is_empty() {
                        if self.draining() && (!pending.is_empty() || !full_loaded) {
                            return Ok(format!(
                                "{}: no new batch started; the undecided changes stay queued",
                                crate::drain::DRAINED
                            ));
                        }
                        if !held_stop.is_empty() {
                            return Ok(held_stop.clone());
                        }
                        return Ok(refused_stop.clone());
                    }
                    // A timeout still falls through to deciding stored heads: a
                    // decision deferred (a rotated disjoint root, say) may need no
                    // new message to become decidable. But a stop request is
                    // checked on the timeout branch too: with no result
                    // pending, SIGTERM must stop the run promptly instead of
                    // waiting for a result that may never arrive (the run
                    // then stops gracefully, changes still queued).
                    let arrived = wait_for_result(&rx, poll)?;
                    let arrived_id = arrived.as_ref().map(|(id, _)| *id);
                    if let Some((id, result)) = arrived {
                        if let Some(flight) = flights.iter_mut().find(|flight| flight.id == id) {
                            flight.result = Some(result);
                        } else if let Some(reason) = lock(&self.dropped_flights).get(&id).cloned() {
                            // A flight this run itself dropped (withdrawn):
                            // its late result is expected and discarded.
                            self.event(
                                "result-discarded",
                                &format!(
                                    "a validation result arrived for flight {id}, dropped \
                                     earlier in this run ({reason}); discarded"
                                ),
                            );
                        } else {
                            self.event(
                                "result-lost",
                                &format!("a validation result arrived for unknown flight {id}"),
                            );
                        }
                        // Only after the result is stored, so `discard` waits for no message
                        // this loop already took.
                        crate::interrupt::check("acting on a finished validation")?;
                        // A refused batch starts again at once, wherever it is in the window, not
                        // when it reaches the head (see `refused_again`).
                        if let Some(index) = flights.iter().position(|flight| flight.id == id) {
                            let flight = &mut flights[index];
                            if flight.probe_for.is_none() {
                                if let Some((job, delay)) = self.refused_again(flight, index == 0) {
                                    self.start_again(scope, &tx, flight, job, delay);
                                }
                            }
                        }
                    }
                    // A red batch behind the head is decided in order, once the batches
                    // beneath it are, but the batches built on its tree cannot land whatever
                    // they are: cancel them now, so their slots take other work at once
                    // instead of waiting for the head.
                    if let Some(id) = arrived_id {
                        if let Some(index) = flights.iter().position(|flight| flight.id == id) {
                            if index > 0
                                && flights[index].stacked
                                && plainly_red(flights[index].result.as_ref())
                            {
                                let red = flights[index].candidate.prs.clone();
                                let cancelled: Vec<i64> = flights
                                    .iter()
                                    .skip(index + 1)
                                    .filter(|flight| !flight.rooted)
                                    .flat_map(|flight| flight.candidate.prs.iter().copied())
                                    .collect();
                                flights[index].stacked = false;
                                self.cut_after(
                                    &mut flights,
                                    index,
                                    &rx,
                                    pending,
                                    "built on a red batch behind the head",
                                );
                                self.event(
                                    "red-behind-head",
                                    &format!(
                                        "{} is red behind the head: {}; it is decided once the \
                                     batches beneath it are, and later batches are built \
                                     beneath it",
                                        list(&red),
                                        if cancelled.is_empty() {
                                            "nothing was built on it".to_owned()
                                        } else {
                                            format!(
                                                "cancelled {}, built on its tree, to be built \
                                             again",
                                                list(&cancelled)
                                            )
                                        }
                                    ),
                                );
                            }
                        }
                    }
                    // A red batch behind the head starts its culprit search
                    // now, as window flights, instead of when it is decided:
                    // with two reds in one run, the second one's probes are
                    // out while the first one's verdict is still waited on.
                    // The decision itself still happens in order, at the
                    // front; batches the decision would not search (a split
                    // batch, a precheck ejection, a suspect flake) are left
                    // to the front, as are searches needing no probe.
                    if let Some(id) = arrived_id {
                        let park = flights
                            .iter()
                            .position(|flight| flight.id == id)
                            .filter(|index| *index > 0)
                            .and_then(|index| {
                                let flight = &flights[index];
                                // Only a root's search is valid before its
                                // turn: its candidate sits on the base, while
                                // a stacked batch's prefixes blame or clear
                                // the batches beneath it, which the in-order
                                // decision may still eject or land.
                                if !flight.rooted
                                    || flight.probe_for.is_some()
                                    || flight.red_work.is_some()
                                    || !plainly_red(flight.result.as_ref())
                                {
                                    return None;
                                }
                                let Some(Ok((vid, ran))) = &flight.result else {
                                    return None;
                                };
                                if (!self.config.validator.confirm_reruns
                                    || self.config.validator.split_red_batches)
                                    && flight.candidate.prs.len() > 1
                                {
                                    return None;
                                }
                                if !self.precheck_culprits(&flight.candidate, ran).is_empty() {
                                    return None;
                                }
                                if self.suspect_flake(&flight.candidate, ran).is_some() {
                                    return None;
                                }
                                match self.start_red(&flight.candidate, &flight.chosen, ran, *vid) {
                                    Ok(RedStart::Work(work)) if work.search.verdict().is_none() => {
                                        Some((index, work))
                                    }
                                    _ => None,
                                }
                            });
                        if let Some((index, mut work)) = park {
                            let probes = work.search.probe_points(self.width);
                            if let Ok(jobs) = self.search_jobs(&work.search, &probes) {
                                work.search.probes = probes;
                                let red_id = flights[index].id;
                                flights[index].stacked = false;
                                flights[index].red_work = Some(*work);
                                self.event(
                                    "confirm-probe",
                                    &format!(
                                        "{} is red behind the head; its culprit search runs as {} window flight(s) while the run goes on",
                                        list(&flights[index].candidate.prs),
                                        jobs.len()
                                    ),
                                );
                                start_probes(&mut flights, &mut next_id, red_id, jobs);
                            }
                        }
                    }
                    // A disjoint root is decided as soon as every batch it
                    // jumped over is decided, with no wait on the rest of
                    // pending or on batches started after it. If any batch it
                    // jumped over landed, the base has moved off its parent
                    // and it is cancelled instead (see `cancel_stale_rooted`
                    // at the top of the loop and after each landing below).
                    self.cancel_stale_rooted(&mut flights, &rx, pending);
                    // A withdrawal recorded while these validations ran
                    // drops its batches before anything is decided, so a
                    // root they held up is promoted in this same pass.
                    self.drop_withdrawn_flights(&mut flights, pending);
                    if let Some(index) = flights.iter().position(|flight| {
                        flight.rooted
                            && flight.result.is_some()
                            && rooted_decidable(flight, &flights)
                    }) {
                        if index > 0 {
                            if let Some(root) = flights.remove(index) {
                                flights.push_front(root);
                            }
                        }
                    }
                    // Land (or search) finished flights in order, except
                    // across stale still-running disjoint roots: a stale
                    // green root requeues on its own arrival, and a plain
                    // green standing on the current base lands behind one
                    // (see `next_decidable_index`).
                    loop {
                        if self.config.keep_stale_roots {
                            let base = lock(&self.base).clone();
                            if let Some(index) = flights.iter().position(|flight| {
                                flight.rooted
                                    && flight.candidate.parent != base
                                    && flight.result.as_ref().is_some_and(|result| {
                                        result.as_ref().is_ok_and(|(_, ran)| ran.green())
                                    })
                            }) {
                                self.requeue_stale_green_root(&mut flights, &rx, pending, index);
                                continue;
                            }
                        }
                        let Some(selected_index) = self.next_decidable_index(&flights, pending)
                        else {
                            break;
                        };
                        // A red head whose culprit-search probes are still out
                        // keeps its place and waits: the run goes on around it.
                        // When the last probe is back, the search resumes and
                        // its verdict decides the batch in order.
                        if flights
                            .front()
                            .is_some_and(|flight| flight.red_work.is_some())
                        {
                            let red_id = flights.front().map(|flight| flight.id).unwrap_or(0);
                            let probes_out = flights.iter().any(|flight| {
                                flight.probe_for == Some(red_id) && flight.result.is_none()
                            });
                            if probes_out {
                                break;
                            }
                            let mut work = flights
                                .front_mut()
                                .and_then(|flight| flight.red_work.take())
                                .expect("red work");
                            let mut results: Vec<JobResult> = Vec::new();
                            let mut kept: VecDeque<Flight> = VecDeque::new();
                            while let Some(flight) = flights.pop_front() {
                                if flight.probe_for == Some(red_id) {
                                    results.push(
                                        flight.result.unwrap_or_else(|| {
                                            Err("missing probe result".to_owned())
                                        }),
                                    );
                                } else {
                                    kept.push_back(flight);
                                }
                            }
                            flights = kept;
                            match self.feed_red(&mut work, results, pending)? {
                                RedStep::Decided(outcome) => {
                                    if let Some(front) = flights.front_mut() {
                                        front.red_outcome = Some(outcome);
                                    }
                                }
                                RedStep::Probing(jobs) => {
                                    self.event(
                                        "confirm-probe",
                                        &format!(
                                            "{} awaits {} more culprit probe(s) as window flights",
                                            list(&work.search.candidate.prs),
                                            jobs.len()
                                        ),
                                    );
                                    if let Some(front) = flights.front_mut() {
                                        front.red_work = Some(work);
                                    }
                                    start_probes(&mut flights, &mut next_id, red_id, jobs);
                                    break;
                                }
                            }
                        }
                        if selected_index == 0
                            && flights.front().is_some_and(|flight| {
                                flight.rooted && !rooted_decidable(flight, &flights)
                            })
                        {
                            break;
                        }
                        if flights[selected_index].rooted {
                            // A rooted batch never lands on a base other
                            // than its parent.
                            let base = lock(&self.base).clone();
                            if flights[selected_index].candidate.parent != base {
                                if self.config.keep_stale_roots
                                    && flights[selected_index].result.as_ref().is_some_and(
                                        |result| result.as_ref().is_ok_and(|(_, ran)| ran.green()),
                                    )
                                {
                                    // A red stale root falls through and
                                    // is decided as usual below.
                                    self.requeue_stale_green_root(
                                        &mut flights,
                                        &rx,
                                        pending,
                                        selected_index,
                                    );
                                    continue;
                                }
                                if !self.config.keep_stale_roots {
                                    self.cancel_rooted(
                                        &mut flights,
                                        &rx,
                                        pending,
                                        "the base moved from the commit it was built on",
                                    );
                                    break;
                                }
                            }
                        }
                        let base_before = lock(&self.base).clone();
                        let Some(mut head) = flights.remove(selected_index) else {
                            break;
                        };
                        let head_prs = head.candidate.prs.clone();
                        // A refusal from behind the head, or one stored while later batches were
                        // cut (see `cut_after`), gets its retries here.
                        if let Some((job, delay)) =
                            self.refused_again(&mut head, selected_index == 0)
                        {
                            self.start_again(scope, &tx, &head, job, delay);
                            flights.insert(selected_index, head);
                            break;
                        }
                        // A batch whose donor job was cancelled as stale
                        // (its candidate no longer contains the base) is
                        // recomposed on the current base, never retried or
                        // decided on the stale candidate.
                        let stale_cancelled = matches!(
                            &head.result,
                            Some(Ok((_, ran))) if ran.cancelled && ran.interrupted.is_none()
                        ) && {
                            let marked = matches!(
                                &head.result,
                                Some(Ok((_, ran))) if ran
                                    .cannot_execute
                                    .as_deref()
                                    .is_some_and(|detail| detail.contains("stale:"))
                            );
                            let base_now = lock(&self.base).clone();
                            marked
                                || (!base_now.is_empty()
                                    && !self
                                        .git
                                        .is_ancestor(&base_now, &head.candidate.tip)
                                        .unwrap_or(true))
                        };
                        if stale_cancelled {
                            if head.stacked {
                                self.discard(
                                    &mut flights,
                                    &rx,
                                    pending,
                                    "the head was cancelled as stale",
                                );
                            }
                            self.event(
                                "stale-cancelled",
                                &format!(
                                    "{} was cancelled as stale on the base it was built \
                                     on; recomposed on the current base",
                                    list(&head.candidate.prs)
                                ),
                            );
                            pending.push_front(head.candidate.prs.clone());
                            continue;
                        }
                        // A batch holding a change withdrawn while it
                        // validated is decided as withdrawn, whatever its
                        // result: never landed, never deferred as refused,
                        // and the run goes on.
                        if let Some(pr) = self.withdrawn_pr(&head.candidate.prs) {
                            if head.stacked {
                                self.discard(&mut flights, &rx, pending, "the head was withdrawn");
                            }
                            let withdrawn_now = crate::intake::pending_withdrawals(self.state);
                            let rest: Vec<i64> = head
                                .candidate
                                .prs
                                .iter()
                                .copied()
                                .filter(|p| !withdrawn_now.contains(p))
                                .collect();
                            self.event(
                                "withdrawn",
                                &format!(
                                    "#{pr} was withdrawn while {} validated; not landing \
                                     it (the withdrawal is applied when this run ends)",
                                    list(&head.candidate.prs)
                                ),
                            );
                            if !rest.is_empty() {
                                pending.push_front(rest);
                            }
                            for gone in head
                                .candidate
                                .prs
                                .iter()
                                .filter(|p| withdrawn_now.contains(p))
                            {
                                self.drop_dependents_because(
                                    *gone,
                                    pending,
                                    &format!("depend on withdrawn #{gone}"),
                                );
                            }
                            continue;
                        }
                        // The batch being decided stays in the window until it is decided.
                        self.publish_window(
                            std::iter::once(head.candidate.prs.clone())
                                .chain(
                                    flights
                                        .iter()
                                        .filter(|flight| flight.probe_for.is_none())
                                        .map(|flight| flight.candidate.prs.clone()),
                                )
                                .collect(),
                        );
                        let (vid, ran) = head
                            .result
                            .unwrap_or_else(|| Err("missing result".to_owned()))?;
                        // A red batch verdict fires on_red once, before
                        // whatever the run decides to do about it.
                        if head.red_outcome.is_none()
                            && !ran.green()
                            && !ran.refused()
                            && !ran.cancelled
                            && ran.infra_blocked.is_empty()
                        {
                            self.fire_hook(
                                "on_red",
                                &head.candidate.prs,
                                serde_json::json!({
                                    "failing": ran
                                        .reproduced()
                                        .iter()
                                        .map(ToString::to_string)
                                        .collect::<Vec<_>>(),
                                    "logs": [ran.log.display().to_string()],
                                    "head": head.candidate.tip,
                                }),
                            );
                        }
                        // Admission refusal, its retries used up (see `refused_again`): defer.
                        // Never land, never search for a culprit, never eject.
                        let outcome = if let Some(outcome) = head.red_outcome.take() {
                            // Decided by the culprit search that ran as
                            // window flights: apply its verdict in order.
                            outcome
                        } else if ran.refused() {
                            let detail = refusal_detail(&ran);
                            self.discard(&mut flights, &rx, pending, "the head was refused");
                            let (retry_after, _) =
                                self.defer_refusal(&head.candidate.prs, &detail)?;
                            deferred_this_run.extend(head.candidate.prs.iter().copied());
                            BatchOutcome::RefusedDeferred(format!(
                                "validation refused for {} ({detail}); stays queued, retry after {retry_after}",
                                list(&head.candidate.prs)
                            ))
                        } else if self.config.validator.empty_red_could_not_run()
                            && ran.is_empty_red()
                        {
                            // A red that recorded no test result, on the could-not-run
                            // path for the runs that reach here unconverted (donor
                            // receipts): no strike, requeued at the same head, counted
                            // against the deferral bound like any refusal.
                            let detail = match ran.exit {
                                Some(code) => {
                                    format!("{} (exit {code})", crate::validate::NO_RECORDED_RESULT)
                                }
                                None => crate::validate::NO_RECORDED_RESULT.to_owned(),
                            };
                            self.discard(&mut flights, &rx, pending, "the head recorded no result");
                            let (retry_after, _) =
                                self.defer_refusal(&head.candidate.prs, &detail)?;
                            deferred_this_run.extend(head.candidate.prs.iter().copied());
                            BatchOutcome::RefusedDeferred(format!(
                                "validation refused for {} ({detail}); stays queued, retry after {retry_after}",
                                list(&head.candidate.prs)
                            ))
                        } else if !ran.infra_blocked.is_empty() {
                            // The host refused every measurement of some tests on the
                            // run and its rerun (INFRA-BLOCKED): no result, so neither
                            // land nor eject; hold for a ruling. Batches behind it were
                            // built on its tree.
                            self.discard(
                                &mut flights,
                                &rx,
                                pending,
                                "the head is held INFRA-BLOCKED",
                            );
                            let until = self.hold_for_ruling(
                                &head.candidate,
                                Hold::InfraBlocked,
                                &ran.infra_blocked,
                                None,
                            )?;
                            BatchOutcome::Deferred(
                                format!(
                                    "validation INFRA-BLOCKED for {} ({} refused on the run and its rerun); held for a ruling until {until}, not landed",
                                    list(&head.candidate.prs),
                                    ids(&ran.infra_blocked.clone())
                                ),
                                head.candidate.prs.clone(),
                            )
                        } else if let Some(ruling) = self.known_flaky(&ran) {
                            // Green only after retries, but every retried test is on the
                            // known-flaky list: the list is the standing ruling, so the
                            // batch lands on this validation with the tests recorded as
                            // flaky.
                            let claim = ValidationClaim::new(
                                head.chosen.selection.clone(),
                                head.chosen.policy.clone(),
                                head.candidate.tip.clone(),
                            );
                            let accepted = Accepted {
                                held: self.held_candidate(&head.candidate, &claim, vid),
                                ruling,
                                flaky: ran.flaky_passes.iter().map(ToString::to_string).collect(),
                            };
                            self.event(
                                "known-flaky",
                                &format!(
                                    "{} passed only after a retry ({}), every one on the \
                                     known-flaky list ({}); landing",
                                    list(&head.candidate.prs),
                                    accepted.flaky.join(", "),
                                    accepted.ruling.reason
                                ),
                            );
                            let outcome = self.land(
                                &head.candidate,
                                claim,
                                vec![vid],
                                ran.flaky_passes.iter().cloned().collect(),
                            )?;
                            if matches!(outcome, BatchOutcome::Done) {
                                window = (window + 1).min(self.max_window);
                                self.log_ruling(KNOWN_FLAKY, &accepted, "landed", "");
                            }
                            outcome
                        } else if ran.green()
                            && !ran.flaky_passes.is_empty()
                            && self.config.validator.green_flaky_lands()
                        {
                            // GREEN_FLAKY, but the validator's policy is to
                            // land it: land on this validation like the
                            // known-flaky path, with the retried tests
                            // recorded, and no hold. The standing ruling is
                            // the config itself.
                            let claim = ValidationClaim::new(
                                head.chosen.selection.clone(),
                                head.chosen.policy.clone(),
                                head.candidate.tip.clone(),
                            );
                            let accepted = Accepted {
                                held: self.held_candidate(&head.candidate, &claim, vid),
                                ruling: Ruling {
                                    by: "validator.green_flaky=land".to_owned(),
                                    reason: format!(
                                        "passed only after a retry: {}",
                                        ids(&ran.flaky_passes.clone())
                                    ),
                                    at: now(),
                                },
                                flaky: ran.flaky_passes.iter().map(ToString::to_string).collect(),
                            };
                            self.event(
                                "green-flaky-landed",
                                &format!(
                                    "{} passed only after a retry ({}); landing by policy",
                                    list(&head.candidate.prs),
                                    accepted.flaky.join(", ")
                                ),
                            );
                            let outcome = self.land(
                                &head.candidate,
                                claim,
                                vec![vid],
                                ran.flaky_passes.iter().cloned().collect(),
                            )?;
                            if matches!(outcome, BatchOutcome::Done) {
                                window = (window + 1).min(self.max_window);
                                self.log_ruling("green-flaky-policy", &accepted, "landed", "");
                            }
                            outcome
                        } else if ran.green() && !ran.flaky_passes.is_empty() {
                            // Green only because some tests passed after a retry
                            // inside the run (GREEN_FLAKY): hold for a ruling,
                            // never land on the plain pass. Batches behind it were
                            // built on its tree. The hold records the candidate, so
                            // an accepted ruling lands it without validating again.
                            self.discard(
                                &mut flights,
                                &rx,
                                pending,
                                "the head is held GREEN_FLAKY",
                            );
                            let claim = ValidationClaim::new(
                                head.chosen.selection.clone(),
                                head.chosen.policy.clone(),
                                head.candidate.tip.clone(),
                            );
                            let held = self.held_candidate(&head.candidate, &claim, vid);
                            let until = self.hold_for_ruling(
                                &head.candidate,
                                Hold::GreenFlaky,
                                &ran.flaky_passes,
                                Some(held),
                            )?;
                            BatchOutcome::Deferred(
                                format!(
                                    "validation GREEN_FLAKY for {} ({} passed only after a retry); held for a ruling until {until}, not landed",
                                    list(&head.candidate.prs),
                                    ids(&ran.flaky_passes.clone())
                                ),
                                head.candidate.prs.clone(),
                            )
                        } else if ran.green() {
                            let claim = ValidationClaim::new(
                                head.chosen.selection.clone(),
                                head.chosen.policy.clone(),
                                head.candidate.tip.clone(),
                            );
                            let outcome =
                                self.land(&head.candidate, claim, vec![vid], BTreeSet::new())?;
                            if matches!(outcome, BatchOutcome::Done) {
                                window = (window + 1).min(self.max_window);
                            }
                            outcome
                        } else if let culprits @ [_, ..] =
                            &self.precheck_culprits(&head.candidate, &ran)[..]
                        {
                            // Every failure is a step the precheck reproduces, and some change
                            // in the batch failed its precheck: that explains the red. Those
                            // changes are ejected and the rest go back as one batch.
                            if head.stacked {
                                self.discard(
                                    &mut flights,
                                    &rx,
                                    pending,
                                    "the head's red is explained by precheck culprits",
                                );
                            }
                            self.eject_precheck_culprits(
                                &head.candidate,
                                &ran,
                                vid,
                                culprits,
                                pending,
                            )?;
                            BatchOutcome::Done
                        } else if (!self.config.validator.confirm_reruns
                            || self.config.validator.split_red_batches)
                            && head.candidate.prs.len() > 1
                        {
                            // Same-commit confirmation is off, or on only for single changes
                            // (`split_red_batches`): a batch of several changes is not searched
                            // here (the probes and the remainder would hold this loop for their
                            // whole length, with no request taken and no free slot filled). Each
                            // change goes back, in order, as a batch of its own: built on the one
                            // before, each is a prefix of the red batch, decided by its own
                            // validation (confirmed before an ejection when confirmation is on).
                            // The window is not halved, so they validate side by side.
                            if head.stacked {
                                self.discard(&mut flights, &rx, pending, "the red head is split");
                            }
                            self.split_red(&head.candidate, &ran, vid, pending);
                            BatchOutcome::Done
                        } else if let Some(tests) = self.suspect_flake(&head.candidate, &ran) {
                            // A single change red only on suspect tests (timeouts, or runs with
                            // no verdict), seen once: held, and those tests run again at its
                            // commit beside the run, which goes on. The window is not halved:
                            // nothing is known against the changes behind it.
                            if head.stacked {
                                self.discard(
                                    &mut flights,
                                    &rx,
                                    pending,
                                    "the head is held as a suspect flake",
                                );
                            }
                            self.hold_suspect(&head.candidate, &head.chosen, vid, &tests)?;
                            BatchOutcome::Done
                        } else {
                            // Everything behind a red batch was built on its tree, unless it
                            // was cut out of the stack when its result came (see `cut_after`).
                            if head.stacked {
                                self.discard(&mut flights, &rx, pending, "the head is red");
                            }
                            // Only a red whose every failure is a timeout or reached no verdict
                            // says the host may be overloaded, so only it halves the window. Any
                            // other red names a culprit and says nothing against the batches
                            // behind it: halving for it kept the window near one while most
                            // batches were red.
                            if ran.suspect_only().is_some() {
                                window = (window / 2).max(1);
                            }
                            // The culprit search runs as ordinary window
                            // flights, not synchronously here: the batch
                            // keeps its place, cut out of the stack, and the
                            // loop goes on while its probes are out.
                            match self.start_red(&head.candidate, &head.chosen, &ran, vid)? {
                                RedStart::Decided(outcome) => outcome,
                                RedStart::Work(mut work) => {
                                    match self.advance_red(&mut work, pending)? {
                                        RedStep::Decided(outcome) => outcome,
                                        RedStep::Probing(jobs) => {
                                            self.event(
                                                "confirm-probe",
                                                &format!(
                                                    "{} is red; its culprit search runs as {} window flight(s) while the run goes on",
                                                    list(&head.candidate.prs),
                                                    jobs.len()
                                                ),
                                            );
                                            let red_id = head.id;
                                            head.stacked = false;
                                            head.result = Some(Ok((vid, ran)));
                                            head.red_work = Some(*work);
                                            flights.push_front(head);
                                            start_probes(&mut flights, &mut next_id, red_id, jobs);
                                            break;
                                        }
                                    }
                                }
                            }
                        };
                        match outcome {
                            BatchOutcome::Done => {}
                            BatchOutcome::BaseMoved(prs) => {
                                self.event(
                                    "base-moved",
                                    &format!("rebuilding {} on the new base", list(&prs)),
                                );
                                self.discard(&mut flights, &rx, pending, "the head's base moved");
                                pending.push_front(prs);
                            }
                            BatchOutcome::Stop(reason, prs) => {
                                // Log the stop at once, before waiting on
                                // anything, then cancel/detach the rest.
                                let waiting: Vec<Vec<i64>> = flights
                                    .iter()
                                    .map(|flight| flight.candidate.prs.clone())
                                    .collect();
                                self.log_stopped(&reason, &waiting);
                                self.discard_detached(&mut flights, pending, "the run stops");
                                if !prs.is_empty() {
                                    pending.push_front(prs);
                                }
                                return Ok(reason);
                            }
                            BatchOutcome::Ejected(prs) => {
                                // Permanent at landing: already ejected in
                                // `land`. Batches built on its tree are
                                // rebuilt on the base; disjoint flights and
                                // the run itself are unaffected.
                                for pr in &prs {
                                    self.drop_dependents(*pr, pending);
                                }
                                if head.stacked {
                                    self.discard(
                                        &mut flights,
                                        &rx,
                                        pending,
                                        "the head was ejected at landing",
                                    );
                                }
                            }
                            BatchOutcome::Deferred(reason, prs) => {
                                // Already recorded as deferred; the held changes stay
                                // queued (not requeued into this run, which would spin
                                // without backoff). A held front item does not block
                                // the disjoint roots behind it: `discard` kept them,
                                // and they land in this run as if the held item were
                                // absent (a change `--after` it was built on its tree
                                // and was discarded with the stack, so it still
                                // waits). Only when no root is left does the run end.
                                if flights.is_empty() {
                                    return Ok(reason);
                                }
                                let roots: Vec<i64> = flights
                                    .iter()
                                    .filter(|flight| flight.rooted)
                                    .flat_map(|flight| flight.candidate.prs.iter().copied())
                                    .collect();
                                self.event(
                                    "held-front",
                                    &format!(
                                        "landing blocked behind {} (held): {}; disjoint \
                                         root(s) {} behind it land in this run as if it \
                                         were absent",
                                        list(&prs),
                                        reason,
                                        list(&roots)
                                    ),
                                );
                                held_stop = reason;
                            }
                            BatchOutcome::RefusedDeferred(reason) => {
                                // Already recorded as deferred; the changes stay queued
                                // and out of this run's plans. The discarded batches
                                // behind it are rebuilt on the base and refill the
                                // window as the loop goes on.
                                refused_stop = reason;
                            }
                            BatchOutcome::Withdrawn(reason) => {
                                // Withdrawn while it validated: not landed,
                                // not requeued (the recorded withdrawal is
                                // applied when this run ends), and the run
                                // goes on. Batches built on its tree are
                                // rebuilt on the base.
                                self.event("withdrawn", &reason);
                                if head.stacked {
                                    self.discard(
                                        &mut flights,
                                        &rx,
                                        pending,
                                        "the head was withdrawn",
                                    );
                                }
                            }
                        }
                        // A landing by the batch just decided moves the base
                        // off a rooted batch's parent: cancel the root at
                        // once, before any other head is decided, so its
                        // validation is cut short and its slot freed.
                        if !self.config.keep_stale_roots
                            && lock(&self.base).as_str() != base_before.as_str()
                        {
                            self.cancel_rooted(
                                &mut flights,
                                &rx,
                                pending,
                                &format!("{} landed and moved the base", list(&head_prs)),
                            );
                        } else if lock(&self.base).as_str() != base_before.as_str() {
                            // Kept stale roots: only those no donor has started.
                            self.cancel_stale_rooted(&mut flights, &rx, pending);
                        }
                    }
                }
            })();
            if let Err(error) = &result {
                self.log_stopped(error, &[]);
                self.discard_detached(&mut flights, pending, "the run stops");
            }
            result
        })
    }

    fn eject(&self, pr: i64, kind: &str, reason: &str, failed: &[TestId]) -> Result<(), String> {
        // Whatever led here may rest on a process the stop killed: never eject after a stop.
        crate::interrupt::check(&format!("ejecting #{pr} ({kind})"))?;
        // Never eject with an empty failed set unnamed: a failed-tests ejection with
        // no failed test names the empty red instead of an empty list.
        let reason_owned;
        let reason = if kind == "failed-tests"
            && failed.is_empty()
            && !reason.contains(crate::validate::NO_RECORDED_RESULT)
        {
            reason_owned = if reason.trim().is_empty() {
                crate::validate::NO_RECORDED_RESULT.to_owned()
            } else {
                format!("{}: {}", crate::validate::NO_RECORDED_RESULT, reason.trim())
            };
            reason_owned.as_str()
        } else {
            reason
        };
        lock(&self.excluded).insert(pr);
        // A class with evidence reads it from the logs of this run's validations that saw
        // these tests fail.
        let log_text = (!failed.is_empty()
            && crate::state::classify_reads_log(&self.config.classify))
        .then(|| {
            let logs: Vec<PathBuf> = lock(&self.report)
                .validations
                .iter()
                .filter(|v| v.failed().iter().any(|test| failed.contains(test)))
                .map(|v| v.log.clone())
                .collect();
            logs.iter()
                .filter_map(|log| read_lossy(log))
                .collect::<Vec<_>>()
                .join("\n")
        });
        let classes = crate::state::classify(&self.config.classify, failed, log_text.as_deref());
        let class_note = if classes.is_empty() {
            String::new()
        } else {
            format!(" [{}]", classes.join(", "))
        };
        let dir = self.run_dir.join("ejections");
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        let report = dir.join(format!("{pr}.md"));
        let mut text = format!("# #{pr} ejected ({kind}){class_note}\n\n{reason}\n");
        if !classes.is_empty() {
            text.push_str(&format!("\nFailure class: {}\n", classes.join(", ")));
        }
        if !failed.is_empty() {
            text.push_str("\nFailed tests:\n");
            for test in failed {
                text.push_str(&format!("- `{test}`\n"));
            }
        }
        // The lines naming the failure (#1198), from the deciding
        // validations' logs (a donor validation's log head carries the
        // receipt's picked lines): the first names the failing test or
        // suite in the eject event below.
        let failure_lines = if failed.is_empty() {
            Vec::new()
        } else {
            let logs: Vec<PathBuf> = lock(&self.report)
                .validations
                .iter()
                .filter(|v| v.failed().iter().any(|test| failed.contains(test)))
                .map(|v| v.log.clone())
                .collect();
            ejection_failure_lines(&logs, &self.config.validator.failure_patterns)
        };
        if !failure_lines.is_empty() {
            text.push_str("\nFailure lines:\n");
            for line in &failure_lines {
                text.push_str(&format!("- {line}\n"));
            }
        }
        let failure_note = failure_lines
            .first()
            .map_or(String::new(), |line| format!("; first failure: {line}"));
        text.push_str(
            "\nValidation logs are under the run's `validations/` directory; `events.jsonl` has the sequence.\n",
        );
        std::fs::write(&report, text)
            .map_err(|error| format!("cannot write {}: {error}", report.display()))?;
        self.event(
            "eject",
            &format!("#{pr} ({kind}){class_note}: {reason}{failure_note}"),
        );
        self.fire_hook(
            "on_eject",
            &[pr],
            serde_json::json!({
                "reason": reason,
                "kind": kind,
                "failing": failed.iter().map(ToString::to_string).collect::<Vec<_>>(),
            }),
        );
        // Failed results from the deciding validations, where recorded.
        let deciding_failed: Vec<TestResult> = {
            let report = lock(&self.report);
            failed
                .iter()
                .map(|id| {
                    report
                        .validations
                        .iter()
                        .rev()
                        .find_map(|v| v.results.result(id))
                        .unwrap_or(TestResult {
                            id: id.clone(),
                            outcome: Outcome::Fail,
                            duration_ms: None,
                            log: None,
                        })
                })
                .collect()
        };
        if !self.simulating() {
            let mut items = lock(&self.items);
            if let Some(item) = items.get_mut(&pr) {
                item.status = ItemStatus::Ejected;
                item.deciding_report = self.run_dir.join("report.md").display().to_string();
                item.deciding_failed = deciding_failed;
                item.log(
                    "ejected",
                    format!("{kind}{class_note}: {reason} (report {})", report.display()),
                );
                self.state.save_item(item)?;
            }
        }
        lock(&self.report).ejected.push(Ejection {
            pr,
            kind: kind.to_owned(),
            reason: reason.to_owned(),
            failed: failed.to_vec(),
            classes,
            report,
            found_by: None,
        });
        Ok(())
    }

    /// Record `prs` as landed at `tip` with `claim` (status, obligation, report).
    fn record_landed(
        &self,
        prs: &[i64],
        tip: &str,
        claim: &ValidationClaim,
        validations: Vec<usize>,
        flaky: BTreeSet<TestId>,
        note: &str,
    ) -> Result<(), String> {
        let old_base = lock(&self.base).clone();
        *lock(&self.base) = tip.to_owned();
        if old_base != tip {
            self.fire_hook(
                "on_base_moved",
                prs,
                serde_json::json!({"old_base": old_base, "new_base": tip}),
            );
        }
        for pr in prs {
            self.fire_hook("on_land", &[*pr], serde_json::json!({"landed_sha": tip}));
        }
        // A landed change's kept validation (if any) is spent.
        if !self.simulating() {
            if let Ok(mut kept) = self.state.kept_validations() {
                let before = kept.len();
                kept.retain(|entry| !entry.prs().iter().any(|pr| prs.contains(pr)));
                if kept.len() != before {
                    let _ = self.state.save_kept_validations(&kept);
                }
            }
        }
        {
            let items = lock(&self.items);
            lock(&self.landed_heads).extend(
                prs.iter()
                    .filter_map(|pr| items.get(pr))
                    .map(|i| i.head.clone()),
            );
        }
        let suffix = if note.is_empty() {
            String::new()
        } else {
            format!("; {note}")
        };
        self.event(
            if self.simulating() {
                "land-simulated"
            } else {
                "landed"
            },
            &format!(
                "{} at {} (validated with {}, {}, policy {}){suffix}",
                list(prs),
                short(tip),
                claim.selection.summary(),
                claim.scope.as_str(),
                claim.policy
            ),
        );
        let run_id = lock(&self.report).run.clone();
        // How each change's original commits landed, for the closing
        // comment (#1171 mq-close-comment): matched by patch-id between the
        // submitted head and the range this landing added, because a rebase
        // rewrites the SHAs. Best-effort: a failure leaves the map empty and
        // the comment keeps its old form; it never fails a landing.
        let landed_maps: BTreeMap<i64, Vec<crate::model::CommitLanding>> = if self.simulating() {
            BTreeMap::new()
        } else {
            let items = lock(&self.items).clone();
            let mut maps = BTreeMap::new();
            for pr in prs {
                let Some(item) = items.get(pr) else { continue };
                let mut exclude: Vec<&str> = vec![old_base.as_str()];
                for other in prs {
                    if other != pr {
                        if let Some(other_item) = items.get(other) {
                            exclude.push(other_item.head.as_str());
                        }
                    }
                }
                let mapped = self
                    .git
                    .own_commits(&item.head, &exclude)
                    .and_then(|originals| self.git.map_commits(&originals, &old_base, tip));
                match mapped {
                    Ok(map) => {
                        maps.insert(*pr, map);
                    }
                    Err(error) => {
                        eprintln!("merge-queue: commit map for #{pr} unavailable: {error}");
                    }
                }
            }
            maps
        };
        let landed_batch = format!("{} at {}", list(prs), short(tip));
        if !self.simulating() {
            {
                let mut items = lock(&self.items);
                for pr in prs {
                    if let Some(item) = items.get_mut(pr) {
                        item.status = ItemStatus::Landed;
                        item.landed_as = tip.to_owned();
                        if let Some(map) = landed_maps.get(pr) {
                            item.landed_map = map.clone();
                        }
                        item.landed_batch = landed_batch.clone();
                        item.next_retry_at.clear();
                        item.last_refusal.clear();
                        item.deciding_report = self.run_dir.join("report.md").display().to_string();
                        item.deciding_failed.clear();
                        // Closed beside the loop (see [`Closer`]), never in it.
                        if self.hosting.is_some() {
                            item.close_pending = true;
                            item.log("close-pending", "to be closed beside the run");
                        }
                        item.log(
                            "landed",
                            format!(
                                "in {} at {tip}; validated with {} ({}, policy {}){suffix}{}",
                                list(prs),
                                claim.selection.summary(),
                                claim.scope.as_str(),
                                claim.policy,
                                if flaky.is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        "; flaky: {}",
                                        flaky
                                            .iter()
                                            .map(ToString::to_string)
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    )
                                }
                            ),
                        );
                        self.state.save_item(item)?;
                    }
                }
            }
            // Requests recorded for a landed change before it landed
            // are moot (#1103): drop them now, under the writer lock
            // this run holds, instead of applying one later and
            // queueing the change again.
            if self.writer.is_some() {
                for pr in prs {
                    let dropped = crate::intake::drop_pending_for(self.state, *pr);
                    if !dropped.is_empty() {
                        self.event(
                            "intake",
                            &format!(
                                "#{pr} landed; dropped {} recorded request(s) from before \
                                 the landing: {}",
                                dropped.len(),
                                dropped
                                    .iter()
                                    .map(|entry| entry.request.describe())
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            ),
                        );
                    }
                }
            }
            if self.hosting.is_some() {
                close_beside(self.state, &self.config);
            }
            if claim.scope == Scope::Focused {
                let index = lock(&self.report).landed.len();
                let obligation = Obligation {
                    id: format!("{run_id}-{index}"),
                    created_at: now(),
                    landed: tip.to_owned(),
                    prs: prs.to_vec(),
                    validated: claim.clone(),
                    discharged: None,
                    failed_runs: Vec::new(),
                };
                self.state.save_obligation(&obligation)?;
                lock(&self.report).obligations.push(obligation.id);
            }
        }
        lock(&self.report).landed.push(Landed {
            prs: prs.to_vec(),
            tip: tip.to_owned(),
            claim: claim.clone(),
            validations,
            flaky,
            note: note.to_owned(),
            at: now(),
        });
        self.prune_donor_jobs(false);
        Ok(())
    }

    /// Land a validated candidate through the configured driver (or the simulated base).
    fn land(
        &self,
        candidate: &Candidate,
        claim: ValidationClaim,
        validations: Vec<usize>,
        flaky: BTreeSet<TestId>,
    ) -> Result<BatchOutcome, String> {
        self.land_with(candidate, claim, validations, flaky, None)
    }

    /// [`Self::land`]. With `ruling`, the candidate was validated by an earlier run and held
    /// for a ruling, which was accepted: that validation is the evidence for the exact-commit
    /// rule, in place of this run's own, and `ruling` says so with the landing.
    fn land_with(
        &self,
        candidate: &Candidate,
        claim: ValidationClaim,
        validations: Vec<usize>,
        flaky: BTreeSet<TestId>,
        ruling: Option<&str>,
    ) -> Result<BatchOutcome, String> {
        crate::interrupt::check(&format!("landing {}", list(&candidate.prs)))?;
        let requiring: Vec<Item> = {
            let items = lock(&self.items);
            candidate
                .prs
                .iter()
                .filter_map(|pr| items.get(pr))
                .filter(|item| !item.requires.is_empty())
                .cloned()
                .collect()
        };
        if !requiring.is_empty() {
            let unmet = ops::peer_holds(&self.config, &requiring)?;
            if let Some(held) = unmet.values().next() {
                return Ok(BatchOutcome::Stop(
                    format!(
                        "#{}: {} (checked again before landing)",
                        held.pr, held.reason
                    ),
                    candidate.prs.clone(),
                ));
            }
        }
        // A change withdrawn while its batch validated (recorded, since this run holds the
        // writer lock) is not landed; the withdrawal is applied when the run ends.
        let withdrawn = crate::intake::pending_withdrawals(self.state);
        if let Some(pr) = candidate.prs.iter().find(|pr| withdrawn.contains(pr)) {
            return Ok(BatchOutcome::Withdrawn(format!(
                "#{pr} was withdrawn while {} validated; not landing it (the withdrawal is \
                 applied when this run ends)",
                list(&candidate.prs)
            )));
        }
        if self.config.exact_sha
            && ruling.is_none()
            && !self.covered(&candidate.tip, &claim.selection)
        {
            return Ok(BatchOutcome::Stop(
                format!(
                    "exact-commit rule: {} has no green coverage of {} recorded at that exact commit; refusing to land",
                    short(&candidate.tip),
                    claim.selection.summary()
                ),
                candidate.prs.clone(),
            ));
        }
        if self.simulating() {
            {
                let mut simulated = lock(&self.simulated);
                if simulated.as_deref() != Some(candidate.parent.as_str()) {
                    return Ok(BatchOutcome::BaseMoved(candidate.prs.clone()));
                }
                *simulated = Some(candidate.tip.clone());
            }
            self.record_landed(
                &candidate.prs,
                &candidate.tip,
                &claim,
                validations,
                flaky,
                ruling.unwrap_or_default(),
            )?;
            return Ok(BatchOutcome::Done);
        }
        let base_ref = format!("refs/heads/{}", self.config.base);
        match self.config.land.driver.as_str() {
            "push" => {
                // A transient remote-side rejection (a remote fault, a 5xx, a
                // dropped connection: anything but a non-fast-forward, which
                // means the base moved and the batch rebuilds) is retried with
                // bounded backoff before the run gives up. The base is checked
                // after every attempt: a base that moved is never retried into.
                let retries = self.config.land.push_retries();
                let mut attempt = 0usize;
                loop {
                    attempt += 1;
                    // Checked fast-forward: the base moves only when it is
                    // still exactly the validated parent, compared atomically
                    // on the side that moves it (old-value `update-ref`
                    // locally, `--force-with-lease` on the remote), never a
                    // blind push. A race that moves the base first refuses
                    // here and re-plans through `BaseMoved` below.
                    let pushed = if self.config.remote.is_empty() {
                        self.git
                            .run(&["update-ref", &base_ref, &candidate.tip, &candidate.parent])
                            .map(drop)
                    } else {
                        let lease = format!("--force-with-lease={base_ref}:{}", candidate.parent);
                        let spec = format!("{}:{base_ref}", candidate.tip);
                        self.git
                            .run_net(&["push", "--quiet", &lease, &self.config.remote, &spec])
                            .map(drop)
                    };
                    let now = self.current_base()?;
                    if let Err(error) = pushed {
                        if now == candidate.tip {
                            // The remote took the push and only the report of it failed (a
                            // dropped connection, a timeout after the update): it landed.
                            self.event(
                                "push",
                                &format!(
                                    "{}: {error}; the base is the pushed tip {}, so it landed",
                                    list(&candidate.prs),
                                    short(&now)
                                ),
                            );
                        } else if now != candidate.parent {
                            return Ok(BatchOutcome::BaseMoved(candidate.prs.clone()));
                        } else if classify_push(&error) == PushFailure::Permanent {
                            // A repository rule forbids this candidate: one
                            // attempt, no retry in this or any later run.
                            // Eject it quoting the rule; other flights and
                            // the run itself are unaffected.
                            let rule = push_rule_line(&error)
                                .unwrap_or_else(|| "repository rule violations".to_owned());
                            let reason = format!(
                                "push declined due to repository rule violations: {rule} \
                                 (attempt {attempt}, not retried: the rule is permanent for this candidate)"
                            );
                            self.event(
                                "push-rule-violation",
                                &format!("{}: {reason}", list(&candidate.prs)),
                            );
                            for pr in &candidate.prs {
                                self.eject(*pr, "push-rule-violation", &reason, &[])?;
                            }
                            return Ok(BatchOutcome::Ejected(candidate.prs.clone()));
                        } else if transient_push_error(&error) && attempt <= retries {
                            let delay = self.config.land.push_retry_backoff()
                                * (1u32 << (attempt - 1).min(16));
                            self.event(
                                "push-retry",
                                &format!(
                                    "{}: transient push failure ({error}); retry {} of {retries} in {}s",
                                    list(&candidate.prs),
                                    attempt,
                                    delay.as_secs()
                                ),
                            );
                            let never = AtomicBool::new(false);
                            if !wait_unless_cancelled(delay, &never) {
                                crate::interrupt::check("retrying a transient push failure")?;
                            }
                            continue;
                        } else if transient_push_error(&error) {
                            return Ok(BatchOutcome::Stop(
                                format!(
                                    "push failed after {} attempts (transient remote rejection): {error}",
                                    attempt
                                ),
                                candidate.prs.clone(),
                            ));
                        } else {
                            return Ok(BatchOutcome::Stop(
                                format!("push failed: {error}"),
                                candidate.prs.clone(),
                            ));
                        }
                    }
                    if now != candidate.tip {
                        return Ok(BatchOutcome::Stop(
                            format!(
                                "pushed {} but the base is now {}; check the base by hand",
                                short(&candidate.tip),
                                short(&now)
                            ),
                            Vec::new(),
                        ));
                    }
                    self.record_landed(
                        &candidate.prs,
                        &now,
                        &claim,
                        validations,
                        flaky,
                        ruling.unwrap_or_default(),
                    )?;
                    return Ok(BatchOutcome::Done);
                }
            }
            "command" => self.land_by_command(
                candidate,
                &claim,
                validations,
                flaky,
                ruling.unwrap_or_default(),
            ),
            other => Err(format!("unknown land.driver {other:?}")),
        }
    }

    /// The per-change driver: run `land.command` once per change and check the resulting tree.
    /// `note` goes with the landing (see [`Self::land_with`]).
    fn land_by_command(
        &self,
        candidate: &Candidate,
        claim: &ValidationClaim,
        validations: Vec<usize>,
        flaky: BTreeSet<TestId>,
        note: &str,
    ) -> Result<BatchOutcome, String> {
        // A per-change driver (such as a hosted rebase merge) rewrites commit IDs, so an
        // unchanged base is recognised by its tree, not its commit.
        let now = self.current_base()?;
        if now != candidate.parent
            && self.git.tree_of(&now)? != self.git.tree_of(&candidate.parent)?
        {
            return Ok(BatchOutcome::BaseMoved(candidate.prs.clone()));
        }
        let items = lock(&self.items).clone();
        let mut tip = now;
        let partial_note = [
            "partial batch: the driver stopped before the rest; this intermediate tree was not validated on its own",
            note,
        ]
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("; ");
        let partial_note = partial_note.as_str();
        for (i, pr) in candidate.prs.iter().enumerate() {
            let item = &items[pr];
            let prefix = self.regenerated_prefix(candidate, i + 1)?;
            let expected_tree = self.git.tree_of(&prefix)?;
            let status = Command::new("sh")
                .arg("-c")
                .arg(&self.config.land.command)
                .current_dir(&self.config.repo)
                .env("MQ_PR", pr.to_string())
                .env("MQ_HEAD_REF", &item.head_ref)
                .env("MQ_HEAD", &item.head)
                .env("MQ_PREFIX", &prefix)
                .env("MQ_EXPECTED_TREE", &expected_tree)
                .env("MQ_PARENT", &tip)
                .env("MQ_BASE", &self.config.base)
                .env("MQ_REMOTE", &self.config.remote)
                .status()
                .map_err(|error| format!("cannot run land.command: {error}"))?;
            let landed_so_far = &candidate.prs[..i];
            if !status.success() {
                if !landed_so_far.is_empty() {
                    self.record_landed(
                        landed_so_far,
                        &tip,
                        claim,
                        validations,
                        flaky,
                        partial_note,
                    )?;
                }
                return Ok(BatchOutcome::Stop(
                    format!(
                        "land.command failed for #{pr} (exit {})",
                        status.code().unwrap_or(-1)
                    ),
                    candidate.prs[i..].to_vec(),
                ));
            }
            let after = self.current_base()?;
            let tree = self.git.tree_of(&after)?;
            if tree != expected_tree {
                if !landed_so_far.is_empty() {
                    self.record_landed(
                        landed_so_far,
                        &tip,
                        claim,
                        validations,
                        flaky,
                        partial_note,
                    )?;
                }
                return Ok(BatchOutcome::Stop(
                    format!(
                        "after landing #{pr} the base tree {} differs from the validated tree {}; check the base by hand",
                        short(&tree),
                        short(&expected_tree)
                    ),
                    Vec::new(),
                ));
            }
            tip = after;
        }
        self.record_landed(&candidate.prs, &tip, claim, validations, flaky, note)?;
        Ok(BatchOutcome::Done)
    }

    /// The changes of a red batch that explain it by their precheck: when every failure of the
    /// run is a step `precheck.covers` names, each change whose head has a kept precheck failure
    /// (quick or background), with that verdict. Empty otherwise.
    fn precheck_culprits(
        &self,
        candidate: &Candidate,
        ran: &Ran,
    ) -> Vec<(i64, crate::precheck::Verdict)> {
        let covers = &self.config.precheck.covers;
        let failed = ran.failed();
        if self.simulating()
            || covers.is_empty()
            || failed.is_empty()
            || !failed.iter().all(|test| covers.contains(&test.step))
        {
            return Vec::new();
        }
        let heads: Vec<(i64, String)> = {
            let items = lock(&self.items);
            candidate
                .prs
                .iter()
                .filter_map(|pr| items.get(pr).map(|item| (*pr, item.head.clone())))
                .collect()
        };
        heads
            .into_iter()
            .filter_map(|(pr, head)| {
                crate::precheck::kept_failure(&self.state.root, &self.config, &head)
                    .map(|verdict| (pr, verdict))
            })
            .collect()
    }

    /// Eject `culprits` (see [`Self::precheck_culprits`]) with their precheck verdicts, and send
    /// the rest of the red batch back at the front of `pending` as one batch: what failed is
    /// explained, so they are not searched or split, and the batch is decided by its own
    /// validation. A change that depends on a culprit is set aside with it.
    fn eject_precheck_culprits(
        &self,
        candidate: &Candidate,
        ran: &Ran,
        vid: usize,
        culprits: &[(i64, crate::precheck::Verdict)],
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<(), String> {
        let failed: Vec<TestId> = ran.failed().into_iter().collect();
        let ejected: BTreeSet<i64> = culprits.iter().map(|(pr, _)| *pr).collect();
        let rest: Vec<i64> = candidate
            .prs
            .iter()
            .copied()
            .filter(|pr| !ejected.contains(pr))
            .collect();
        self.event(
            "precheck-culprit",
            &format!(
                "v{vid} {} red ({}): {} failed the precheck, which reproduces that; ejected{}",
                list(&candidate.prs),
                ids(&failed),
                list(&ejected.iter().copied().collect::<Vec<_>>()),
                if rest.is_empty() {
                    String::new()
                } else {
                    format!(", and {} go back as one batch", list(&rest))
                }
            ),
        );
        if !rest.is_empty() {
            pending.push_front(rest);
        }
        for (pr, verdict) in culprits {
            let kept =
                crate::precheck::verdict_path(&self.state.root, &verdict.head, &verdict.command);
            self.eject(*pr, "precheck", &verdict.refusal(*pr, &kept), &failed)?;
            self.drop_dependents(*pr, pending);
        }
        Ok(())
    }

    /// A red batch of several changes with same-commit confirmation off: each change goes back
    /// at the front of `pending`, in order, as a batch of its own, and stays alone in every
    /// later plan of this run.
    fn split_red(
        &self,
        candidate: &Candidate,
        ran: &Ran,
        vid: usize,
        pending: &mut VecDeque<Vec<i64>>,
    ) {
        let failed: Vec<TestId> = ran.failed().into_iter().collect();
        self.event(
            "split",
            &format!(
                "v{vid} {} red ({}); each change goes back as a batch of its own, in order",
                list(&candidate.prs),
                if failed.is_empty() {
                    format!(
                        "exit {}",
                        ran.exit.map_or("none".to_owned(), |code| code.to_string())
                    )
                } else {
                    ids(&failed)
                }
            ),
        );
        lock(&self.solo).extend(candidate.prs.iter().copied());
        for pr in candidate.prs.iter().rev() {
            pending.push_front(vec![*pr]);
        }
    }

    /// A red batch: find culprits with failed-test-only probes, eject them, and land the rest.
    /// Begin deciding a red batch: the work its culprit search needs, or the
    /// decision itself when no search can name a culprit (an unconverted empty
    /// red). The search then advances with [`Runner::advance_red`] and
    /// [`Runner::feed_red`], synchronously or as window flights.
    fn start_red(
        &self,
        candidate: &Candidate,
        chosen: &Chosen,
        ran: &Ran,
        vid: usize,
    ) -> Result<RedStart, String> {
        // An unconverted empty red (a donor receipt) on the could-not-run path
        // defers here as in the batch decision: it can name no culprit.
        if self.config.validator.empty_red_could_not_run() && ran.is_empty_red() {
            let detail = match ran.exit {
                Some(code) => {
                    format!("{} (exit {code})", crate::validate::NO_RECORDED_RESULT)
                }
                None => crate::validate::NO_RECORDED_RESULT.to_owned(),
            };
            let (retry_after, _) = self.defer_refusal(&candidate.prs, &detail)?;
            return Ok(RedStart::Decided(BatchOutcome::Deferred(
                format!(
                    "validation refused for {} ({detail}); stays queued, retry after {retry_after}",
                    list(&candidate.prs)
                ),
                candidate.prs.clone(),
            )));
        }
        let seen_failed = ran.failed();
        // Without per-test attribution the only focus available is the batch's own selection.
        let focus = if ran.results.unattributed {
            chosen.selection.clone()
        } else {
            Selection::of(seen_failed.iter().cloned())
        };
        // Tests the batch run did not see pass cannot be carried forward to a remainder.
        let unproven: BTreeSet<TestId> = not_passed(ran);
        // The red run attributed its failures to named tests (not only an exit status).
        let attributed = !ran.results.unattributed && !seen_failed.is_empty();
        // Every failure of the red run is a deterministic check: seen once, it is confirmed.
        let deterministic = ran.deterministic_red();
        let mut base = self.base_evidence(candidate, &focus);
        let suspect = self.note_base_failure(candidate, &seen_failed);
        if suspect.is_some() {
            base = BaseEvidence::default();
        }
        if let Some(shared) = &suspect {
            self.event(
                "base-suspect",
                &format!(
                    "base {} is suspect: disjoint batches on it fail {}; holding {} for a base probe, nothing ejected and nothing new started on it",
                    short(&candidate.parent),
                    ids(&shared.iter().cloned().collect::<Vec<_>>()),
                    list(&candidate.prs)
                ),
            );
        }
        let search = CulpritSearch::new(
            candidate,
            &focus,
            &seen_failed,
            deterministic,
            self.config.trust_base,
            self.config.validator.confirm_reruns,
            base,
        );
        Ok(RedStart::Work(Box::new(RedWork {
            chosen: chosen.clone(),
            seen_failed,
            unproven,
            validations: vec![vid],
            flaky: BTreeSet::new(),
            carried: false,
            attributed,
            deterministic,
            search,
            base_suspect: suspect.is_some(),
        })))
    }

    /// Advance a red batch's search until it needs probes or is decided.
    fn advance_red(
        &self,
        work: &mut RedWork,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<RedStep, String> {
        loop {
            if let Some(culprit) = work.search.verdict() {
                if let Some(outcome) = self.finish_red(work, culprit, pending)? {
                    return Ok(RedStep::Decided(outcome));
                }
                continue;
            }
            let probes = work.search.probe_points(self.width);
            let jobs = self.search_jobs(&work.search, &probes)?;
            work.search.probes = probes;
            return Ok(RedStep::Probing(jobs));
        }
    }

    /// Feed one round of probe results into a red batch's search and advance it.
    fn feed_red(
        &self,
        work: &mut RedWork,
        results: Vec<JobResult>,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<RedStep, String> {
        let probes = std::mem::take(&mut work.search.probes);
        if let Some(culprit) =
            work.search
                .record(&probes, results, self.config.validator.confirm_reruns)?
        {
            if let Some(outcome) = self.finish_red(work, culprit, pending)? {
                return Ok(RedStep::Decided(outcome));
            }
        }
        self.advance_red(work, pending)
    }

    /// Decide a red batch on its culprit search's verdict. `None` means the
    /// search starts again on a remainder (a culprit was ejected and the rest
    /// came back red), with `work` updated for it.
    fn finish_red(
        &self,
        work: &mut RedWork,
        culprit: Culprit,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<Option<BatchOutcome>, String> {
        let chosen = &work.chosen;
        let mut current = work.search.candidate.clone();
        let mut seen_failed = std::mem::take(&mut work.seen_failed);
        let mut unproven = std::mem::take(&mut work.unproven);
        let mut validations = std::mem::take(&mut work.validations);
        let mut flaky = std::mem::take(&mut work.flaky);
        let mut carried = work.carried;
        let mut attributed = work.attributed;
        let mut focus = work.search.focus.clone();
        {
            match culprit {
                Culprit::Refused(detail) if attributed => {
                    return self
                        .red_without_probe(&current, &seen_failed, &detail, pending)
                        .map(Some);
                }
                Culprit::Refused(detail) => {
                    let (retry_after, _) = self.defer_refusal(&current.prs, &detail)?;
                    return Ok(Some(BatchOutcome::Deferred(
                        format!(
                            "validation refused for {} ({detail}); stays queued, retry after {retry_after}",
                            list(&current.prs)
                        ),
                        current.prs.clone(),
                    )));
                }
                Culprit::Inconclusive(detail) => {
                    // Hold only this batch (still queued, nothing ejected)
                    // and let the run decide the flights behind it (#1379).
                    let reason = format!(
                        "culprit search inconclusive for {}: {detail}; no culprit named, nothing ejected; the changes stay queued",
                        list(&current.prs)
                    );
                    self.event("inconclusive", &reason);
                    return Ok(Some(BatchOutcome::Deferred(reason, current.prs.clone())));
                }
                Culprit::Stale => {
                    self.event(
                        "stale-probe",
                        &format!(
                            "a culprit-search probe for {} was cancelled as stale; \
                             the search is abandoned and the batch is recomposed on \
                             the current base",
                            list(&current.prs)
                        ),
                    );
                    pending.push_front(current.prs.clone());
                    return Ok(Some(BatchOutcome::Done));
                }
                Culprit::BaseRed(tests, confirmation) => {
                    return Ok(Some(BatchOutcome::Stop(
                        format!(
                            "the base {} itself fails {} ({confirmation}); fix the base first",
                            short(&current.parent),
                            failed_label(&tests.into_iter().collect::<Vec<_>>())
                        ),
                        current.prs.clone(),
                    )));
                }
                // A rerun of a red batch that passed only after retries of tests all on the
                // known-flaky list is a plain flaky pass: the list is the standing ruling.
                Culprit::Held(Hold::GreenFlaky, tests)
                    if self
                        .known_flaky_list()
                        .is_some_and(|list| list.cover_all(&tests).is_some()) =>
                {
                    self.event(
                        "known-flaky",
                        &format!(
                            "the rerun of {} passed only after retries of {}, every one on the \
                             known-flaky list",
                            list(&current.prs),
                            ids(&tests)
                        ),
                    );
                    flaky.extend(tests);
                    let mut claim = ValidationClaim::new(
                        chosen.selection.clone(),
                        chosen.policy.clone(),
                        current.tip.clone(),
                    );
                    if carried {
                        claim.policy = format!("carried-forward+delta({})", chosen.policy);
                        claim.scope = Scope::Focused;
                    }
                    return self.land(&current, claim, validations, flaky).map(Some);
                }
                // The hold of a red batch's rerun records no candidate: what was validated
                // there is the rerun of its failed tests, not a green batch to land as is.
                Culprit::Held(hold, tests) => {
                    let until = self.hold_for_ruling(&current, hold, &tests, None)?;
                    return Ok(Some(BatchOutcome::Deferred(
                        format!(
                            "{} rerun of {} on the same tree ({}); held for a ruling until {until}, not landed",
                            hold.label(),
                            list(&current.prs),
                            ids(&tests)
                        ),
                        current.prs.clone(),
                    )));
                }
                Culprit::Flaky(tests) => {
                    self.event(
                        "flaky",
                        &format!(
                            "{} failed, then passed on the same tree",
                            ids(&tests.iter().cloned().collect::<Vec<_>>())
                        ),
                    );
                    flaky.extend(tests);
                    let mut claim = ValidationClaim::new(
                        chosen.selection.clone(),
                        chosen.policy.clone(),
                        current.tip.clone(),
                    );
                    if carried {
                        claim.policy = format!("carried-forward+delta({})", chosen.policy);
                        claim.scope = Scope::Focused;
                    }
                    return self.land(&current, claim, validations, flaky).map(Some);
                }
                Culprit::Found {
                    index,
                    failed,
                    flaky: flaked,
                    confirmation,
                } => {
                    flaky.extend(flaked);
                    let culprit = current.prs[index];
                    // A suspect base is held and probed, never blamed on a
                    // singleton: two disjoint batches failed the same test
                    // on it.
                    if index == 0 {
                        let shared = self.base_suspect_shared(&current, &failed);
                        if work.base_suspect || shared.is_some() {
                            let shared = shared.unwrap_or_else(|| failed.clone());
                            self.event(
                                "base-suspect",
                                &format!(
                                    "base {} is suspect: disjoint batches on it fail {}; holding {} for a base probe, nothing ejected",
                                    short(&current.parent),
                                    ids(&shared.iter().cloned().collect::<Vec<_>>()),
                                    list(&current.prs)
                                ),
                            );
                            return Ok(Some(BatchOutcome::Stop(
                                format!(
                                    "base {} is suspect: disjoint batches on it fail {}; held for a base probe, nothing ejected",
                                    short(&current.parent),
                                    ids(&shared.iter().cloned().collect::<Vec<_>>())
                                ),
                                current.prs.clone(),
                            )));
                        }
                    }
                    let base_note = if index != 0 {
                        String::new()
                    } else if let Some(exit) = work.search.base_probe_unqualified {
                        format!(
                            "; the base probe passed every selected test but exited {exit} (the validator's receipt did not qualify)"
                        )
                    } else if work.search.base_synthetic {
                        " (assumed: trust_base)".to_owned()
                    } else if !work.search.base_queue_landing {
                        format!(
                            "; the base {} is not a queue landing (it reached the branch outside a validated landing)",
                            short(&current.parent)
                        )
                    } else {
                        String::new()
                    };
                    let reason = if failed.is_empty() {
                        format!(
                            "{} with #{culprit} on top of {} ({confirmation}) and pass without it{base_note}",
                            crate::validate::NO_RECORDED_RESULT,
                            if index == 0 {
                                format!("the base {}", short(&current.parent))
                            } else {
                                list(&current.prs[..index])
                            }
                        )
                    } else {
                        format!(
                            "{} fail with #{culprit} on top of {} ({confirmation}) and pass without it{base_note}",
                            ids(&failed.iter().cloned().collect::<Vec<_>>()),
                            if index == 0 {
                                format!("the base {}", short(&current.parent))
                            } else {
                                list(&current.prs[..index])
                            }
                        )
                    };
                    // Before removing it, learn what else the culprit's change affects.
                    // Both prefixes are regenerated on demand: `select` runs in a
                    // checkout of the first and may read generated files.
                    let after = self.regenerated_prefix(&current, index + 1)?;
                    let before = self.regenerated_prefix(&current, index)?;
                    let affected = self
                        .select(&after, &before)
                        .map(|chosen| chosen.selection)
                        .unwrap_or(Selection::All);
                    self.eject(
                        culprit,
                        "failed-tests",
                        &reason,
                        &failed.iter().cloned().collect::<Vec<_>>(),
                    )?;
                    // The latest red validation of this candidate (the batch, or a remainder
                    // after an earlier ejection) is the one whose search named the culprit.
                    if let Some(ejection) = lock(&self.report).ejected.last_mut() {
                        ejection.found_by = validations.last().copied();
                    }
                    self.drop_dependents(culprit, pending);
                    let mut rebuilt = self.build_and_eject(
                        &current.parent,
                        &current.prs,
                        pending,
                        &format!(" once #{culprit} is removed"),
                    )?;
                    if rebuilt.prs.is_empty() {
                        return Ok(Some(BatchOutcome::Done));
                    }
                    // The remainder is the same batch without the culprit,
                    // measured against the same base as the original (#1111).
                    rebuilt.base.clone_from(&current.base);
                    // Delta revalidation: the failed tests, the tests not yet seen passing, and
                    // whatever the removed change touched, within what the batch selected. Under
                    // the exact-commit rule nothing carries over: the remainder reruns it all.
                    let exact = self.config.exact_sha;
                    let delta = if exact {
                        chosen.selection.clone()
                    } else {
                        focus
                            .union(&affected)
                            .intersect(&chosen.selection)
                            .union(&focus)
                            .union(&Selection::of(unproven.iter().cloned()))
                    };
                    let (rid, rran) = self
                        .validate_all(vec![Job {
                            purpose: "remainder",
                            mq_purpose: "remainder",
                            prs: rebuilt.prs.clone(),
                            commit: rebuilt.tip.clone(),
                            parent: rebuilt.parent.clone(),
                            base: rebuilt.base.clone(),
                            speculation: None,
                            selection: delta.clone(),
                            peripheral: false,
                            rooted: false,
                            policy: if exact {
                                chosen.policy.clone()
                            } else {
                                format!("delta-after-eject({})", chosen.policy)
                            },
                            // A remainder that runs the complete suite runs what the batch ran
                            // beyond it too (the culprit's included: running more never hides
                            // anything); a focused delta already names the failed ones.
                            extra: if delta.is_all() {
                                chosen.extra.clone()
                            } else {
                                BTreeSet::new()
                            },
                        }])
                        .pop()
                        .ok_or("no remainder result")??;
                    validations.push(rid);
                    if rran.refused() {
                        let detail = refusal_detail(&rran);
                        let (retry_after, _) = self.defer_refusal(&rebuilt.prs, &detail)?;
                        return Ok(Some(BatchOutcome::Deferred(
                            format!(
                                "validation refused for {} ({detail}); stays queued, retry after {retry_after}",
                                list(&rebuilt.prs)
                            ),
                            rebuilt.prs.clone(),
                        )));
                    }
                    if rran.green() {
                        let claim = if exact {
                            ValidationClaim::new(
                                chosen.selection.clone(),
                                chosen.policy.clone(),
                                rebuilt.tip.clone(),
                            )
                        } else {
                            // The tree differs from the batch's validated tree only by the
                            // removed change; tests outside the delta are carried forward.
                            ValidationClaim {
                                selection: chosen.selection.clone(),
                                policy: format!("carried-forward+delta({})", chosen.policy),
                                scope: Scope::Focused,
                                commit: rebuilt.tip.clone(),
                            }
                        };
                        return self.land(&rebuilt, claim, validations, flaky).map(Some);
                    }
                    let passed_now: BTreeSet<TestId> = rran
                        .results
                        .results
                        .iter()
                        .filter(|(_, outcome)| **outcome == Outcome::Pass)
                        .map(|(id, _)| id.clone())
                        .collect();
                    unproven = unproven
                        .difference(&passed_now)
                        .cloned()
                        .chain(not_passed(&rran))
                        .collect();
                    seen_failed = rran.failed();
                    attributed = !rran.results.unattributed && !seen_failed.is_empty();
                    work.deterministic = rran.deterministic_red();
                    focus = if rran.results.unattributed {
                        delta
                    } else {
                        Selection::of(seen_failed.iter().cloned())
                    };
                    current = rebuilt;
                    carried = !self.config.exact_sha;
                }
            }
        }
        // The remainder came back red: search it again, from its own red run.
        work.seen_failed = seen_failed.clone();
        work.unproven = unproven;
        work.validations = validations;
        work.flaky = flaky;
        work.carried = carried;
        work.attributed = attributed;
        let base = if work.base_suspect {
            BaseEvidence::default()
        } else {
            self.base_evidence(&current, &focus)
        };
        work.search = CulpritSearch::new(
            &current,
            &focus,
            &seen_failed,
            work.deterministic,
            self.config.trust_base,
            self.config.validator.confirm_reruns,
            base,
        );
        Ok(None)
    }

    /// A red validation that named failed tests, whose follow-up probe could not run. The red
    /// run is the verdict; the probe would only have narrowed it (which change, or flaky?), so
    /// its failure is recorded and never turns a known red into a retry. A single change is
    /// ejected (or, under `validator.red_without_probe: hold`, held for its owner). Several
    /// changes cannot be told apart without probes: each goes back as a batch of its own, so
    /// its own validation (of a different commit) decides it.
    fn red_without_probe(
        &self,
        current: &Candidate,
        failed: &BTreeSet<TestId>,
        detail: &str,
        pending: &mut VecDeque<Vec<i64>>,
    ) -> Result<BatchOutcome, String> {
        let skipped = format!(
            "culprit narrowing and the flaky check were skipped: the probe could not run ({detail})"
        );
        let failed_ids = failed.iter().cloned().collect::<Vec<_>>();
        if let [pr] = current.prs[..] {
            let reason = if failed_ids.is_empty() {
                format!(
                    "{} in the validation of #{pr} on top of {}; {skipped}",
                    crate::validate::NO_RECORDED_RESULT,
                    short(&current.parent)
                )
            } else {
                format!(
                    "{} failed in the validation of #{pr} on top of {}; {skipped}",
                    ids(&failed_ids),
                    short(&current.parent)
                )
            };
            self.event("narrowing-skipped", &reason);
            if self.config.validator.hold_red_without_probe() {
                self.hold_for_owner(&[pr], &reason)?;
                return Ok(BatchOutcome::Deferred(
                    format!("#{pr} held for its owner: {reason}"),
                    vec![pr],
                ));
            }
            self.eject(pr, "failed-tests", &reason, &failed_ids)?;
            self.drop_dependents(pr, pending);
            return Ok(BatchOutcome::Done);
        }
        self.event(
            "narrowing-skipped",
            &format!(
                "{} {} {}; {skipped}; validating each change on its own",
                failed_label(&failed_ids),
                if failed_ids.is_empty() {
                    "in"
                } else {
                    "failed in"
                },
                list(&current.prs)
            ),
        );
        lock(&self.solo).extend(current.prs.iter().copied());
        for pr in current.prs.iter().rev() {
            pending.push_front(vec![*pr]);
        }
        Ok(BatchOutcome::Done)
    }

    /// Hold `prs` for their owner with `reason` (escalated, as after the deferral bound), with
    /// an alarm. Shadow runs record it in the shadow ledger.
    /// Hold exact merge changes the branch rules forbid, before validating
    /// them (see `ops::check_exact_merge`). Unreadable rules only warn.
    fn hold_exact_forbidden(&self) -> Result<(), String> {
        if self.simulating() || self.config.exact_merge_allowed {
            return Ok(());
        }
        let exact: Vec<(i64, String)> = lock(&self.items)
            .values()
            .filter(|item| item.status == ItemStatus::Queued && item.exact)
            .map(|item| (item.pr, item.head.clone()))
            .collect();
        if exact.is_empty() {
            return Ok(());
        }
        // One rules reading per run, shared by every exact change.
        let mut rule: Option<Option<String>> = None;
        for (pr, head) in exact {
            let merge = self.git.is_merge(&head).unwrap_or_default();
            if !merge {
                continue;
            }
            let verdict = rule.get_or_insert_with(|| {
                match crate::github::Hosting::new(
                    &self.config.github,
                    &self.state.root,
                    self.config.net_timeout(),
                ) {
                    Ok(hosting) => hosting
                        .linear_history_rule(&self.config.base)
                        .ok()
                        .flatten(),
                    Err(_) => None,
                }
            });
            if let Some(rule) = verdict {
                let reason = format!(
                    "{rule} forbids merge commits on {}; #{pr} is an exact merge, held before validation",
                    self.config.base
                );
                self.hold_for_owner(&[pr], &reason)?;
            }
        }
        Ok(())
    }

    fn hold_for_owner(&self, prs: &[i64], reason: &str) -> Result<(), String> {
        if !self.simulating() {
            let mut items = lock(&self.items);
            for pr in prs {
                if let Some(item) = items.get_mut(pr) {
                    item.escalated = reason.to_owned();
                    item.next_retry_at.clear();
                    item.deciding_report = self.run_dir.join("report.md").display().to_string();
                    item.log("escalated", reason);
                    self.state.save_item(item)?;
                }
            }
        } else {
            let items = lock(&self.items);
            let mut ledger = self.state.shadow_refusals()?;
            for pr in prs {
                let head = items
                    .get(pr)
                    .map(|item| item.head.clone())
                    .unwrap_or_default();
                let entry = ledger.entry(*pr).or_default();
                entry.head = head;
                entry.escalated = reason.to_owned();
            }
            self.state.save_shadow_refusals(&ledger)?;
        }
        lock(&self.excluded).extend(prs.iter().copied());
        lock(&self.report).deferred.push(Deferred {
            prs: prs.to_vec(),
            reason: reason.to_owned(),
            retry_after: String::new(),
            refusals: 0,
            escalated: prs.to_vec(),
        });
        let alarm = format!(
            "ALARM: {} escalated to the owner: {reason}; held until `merge-queue retry`",
            list(prs)
        );
        eprintln!("merge-queue: {alarm}");
        self.event("escalated", &alarm);
        Ok(())
    }

    /// The probe jobs for one round of `search` at `probes`. Probe commits are regenerated
    /// on demand: the validator runs in a checkout of the prefix and may read generated
    /// files, so a stale prefix could blame the wrong change.
    fn search_jobs(&self, search: &CulpritSearch, probes: &[usize]) -> Result<Vec<Job>, String> {
        let mut jobs = Vec::with_capacity(probes.len());
        for i in probes {
            jobs.push(Job {
                purpose: "probe",
                mq_purpose: probe_mq_purpose(*i, search.candidate.prs.len()),
                prs: search.candidate.prs[..*i].to_vec(),
                commit: self.regenerated_prefix(&search.candidate, *i)?,
                parent: search.candidate.parent.clone(),
                base: search.candidate.base.clone(),
                speculation: None,
                selection: search.focus.clone(),
                policy: "failed-tests".to_owned(),
                extra: BTreeSet::new(),
                peripheral: false,
                rooted: false,
            });
        }
        Ok(jobs)
    }

    /// Run the complete suite on the current base. A green run discharges every open obligation
    /// it covers; a red one is recorded on them and leaves them open.
    pub fn widen(&self) -> Result<(), String> {
        let open: Vec<Obligation> = self
            .state
            .obligations()?
            .into_iter()
            .filter(|obligation| obligation.discharged.is_none())
            .collect();
        if open.is_empty() {
            self.event("widen", "no open obligations");
            return Ok(());
        }
        let base = self.current_base()?;
        *lock(&self.base) = base.clone();
        let (validation_id, ran) = self
            .validate_all(vec![Job {
                purpose: "widen",
                mq_purpose: "widen",
                prs: open.iter().flat_map(|o| o.prs.clone()).collect(),
                commit: base.clone(),
                parent: base.clone(),
                base: base.clone(),
                speculation: None,
                selection: Selection::All,
                policy: "all".to_owned(),
                extra: BTreeSet::new(),
                peripheral: false,
                rooted: false,
            }])
            .pop()
            .ok_or("no widen result")??;
        if ran.refused() {
            // Not green, not red: discharge nothing, record no failed run, retry later.
            self.event(
                "widen",
                &format!(
                    "complete run refused on {} ({}); obligation(s) stay open, retry later",
                    short(&base),
                    refusal_detail(&ran)
                ),
            );
            return Ok(());
        }
        let failed = ran.failed();
        let mut covered = 0;
        for mut obligation in open {
            if !self.git.is_ancestor(&obligation.landed, &base)? {
                continue;
            }
            covered += 1;
            let record = Discharge {
                at: now(),
                commit: base.clone(),
                exit: ran.exit,
                results: ran.results.clone(),
                validation_id: Some(validation_id),
            };
            if ran.green() {
                obligation.discharged = Some(record);
            } else {
                obligation.failed_runs.push(record);
            }
            self.state.save_obligation(&obligation)?;
        }
        self.event(
            "widen",
            &if ran.green() {
                format!(
                    "complete run green on {}; {covered} obligation(s) discharged",
                    short(&base)
                )
            } else {
                format!(
                    "complete run RED on {}: {}; {covered} obligation(s) stay open (focused landings since the last green complete run are the suspects)",
                    short(&base),
                    ids(&failed.into_iter().collect::<Vec<_>>())
                )
            },
        );
        Ok(())
    }
}

/// Cancel every flight, wait for each to report, and return their batches to the queue front in
/// their original order.
/// The batch in flight the next batch is built on: the last one not cut out of the stack.
fn stack_top(flights: &VecDeque<Flight>) -> Option<&Flight> {
    flights.iter().rev().find(|flight| flight.stacked)
}

/// How a landing-push failure should be treated: one classifier for every
/// push failure, so the transient retry and the permanent rule-violation
/// handling can never disagree about the same message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PushFailure {
    /// A remote fault, dropped connection or SSH/proxy transport error:
    /// retry with `push_retries` and backoff; the change is not at fault.
    Transient,
    /// A repository rule forbids this candidate on this branch: never
    /// retried, for this candidate or in a later run.
    Permanent,
    /// Neither: no retry; the run stops and a human looks.
    Unknown,
}

/// SSH/proxy transport markers in a push failure: the push never reached a
/// remote that could judge the change.
const SSH_TRANSPORT_MARKERS: [&str; 6] = [
    "kex_exchange_identification",
    "banner exchange",
    "connection to unknown port",
    "ssh: connect to host",
    "connection closed by remote host",
    "connection reset by peer",
];

/// Classify a landing-push failure (see [`PushFailure`]). Permanent is
/// checked first, so a rule violation wrapped in transport noise is still
/// permanent; a non-fast-forward is `Unknown` here (the landing path checks
/// the moved base before it classifies).
pub fn classify_push(error: &str) -> PushFailure {
    let lower = error.to_lowercase();
    if lower.contains("gh013")
        || lower.contains("repository rule violations")
        || lower.contains("push declined due to repository rule violations")
    {
        return PushFailure::Permanent;
    }
    if lower.contains("non-fast-forward") || lower.contains("non fast forward") {
        return PushFailure::Unknown;
    }
    let transport = SSH_TRANSPORT_MARKERS
        .iter()
        .any(|needle| lower.contains(needle));
    // `Could not read from remote repository` is a transport failure only
    // when an SSH/proxy error precedes it; alone it can be a plain refusal.
    if transport && lower.contains("could not read from remote repository") {
        return PushFailure::Transient;
    }
    if [
        "fatal error in commit_refs",
        "remote rejected",
        "connection reset",
        "connection closed",
        "remote end hung up",
        "timed out",
        "timeout",
        "502",
        "503",
        "504",
        "bad gateway",
        "service unavailable",
        "internal server error",
        "internal error",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || transport
    {
        return PushFailure::Transient;
    }
    PushFailure::Unknown
}

/// The repository-rule line a permanent push failure quotes, for an ejection
/// or hold reason: the specific violated rule when the output names one,
/// else the GH013 / rule-violations header.
pub fn push_rule_line(error: &str) -> Option<String> {
    let clean = |line: &str| {
        line.trim_start_matches("remote:")
            .trim()
            .trim_start_matches("error:")
            .trim()
            .trim_start_matches("- ")
            .trim()
            .to_owned()
    };
    for needle in ["must not contain merge commits", "required_linear_history"] {
        if let Some(line) = error
            .lines()
            .map(str::trim)
            .find(|line| line.to_lowercase().contains(needle))
        {
            return Some(clean(line));
        }
    }
    error
        .lines()
        .map(str::trim)
        .find(|line| {
            let lower = line.to_lowercase();
            lower.contains("repository rule violations") || lower.contains("gh013")
        })
        .map(clean)
}

/// Whether a push failure is a transient remote-side rejection worth retrying:
/// a remote fault or a dropped connection, never a non-fast-forward (the base
/// moved; the batch rebuilds instead) and never a plain local refusal.
fn transient_push_error(error: &str) -> bool {
    classify_push(error) == PushFailure::Transient
}

/// Whether a rooted batch may be decided now: every batch it jumped over (in
/// flight when it started, ahead of it in plan order) has left the window, so
/// none of them can still land ahead of it. Batches started after it, and
/// batches still waiting in `pending`, do not delay its decision.
fn rooted_decidable(flight: &Flight, flights: &VecDeque<Flight>) -> bool {
    flight.rooted
        && flight
            .jumped_over
            .iter()
            .all(|id| flights.iter().all(|other| other.id != *id))
}

/// Places taken in the window: every batch in flight but one cut out of the stack, which only
/// waits for its turn to be decided. A disjoint root holds a place: it is validating.
/// A culprit-search probe holds one too, and the red batch waiting on it keeps
/// its place: refills neither build on its tree (it is cut out of the stack)
/// nor jump its slot onto the base while its verdict is out.
fn occupied(flights: &VecDeque<Flight>) -> usize {
    flights
        .iter()
        .filter(|flight| {
            flight.stacked
                || flight.rooted
                || flight.probe_for.is_some()
                || flight.red_work.is_some()
        })
        .count()
}

/// Whether a flight survives a discard of the batches around it: disjoint
/// roots (built on the base), culprit-search probes, and the red batches
/// waiting on them (their searches resume when the probes return).
fn kept_in_discard(flight: &Flight) -> bool {
    flight.rooted || flight.probe_for.is_some() || flight.red_work.is_some()
}

/// How a dropped flight's held result reads in the no-silent-drop record,
/// in `validate_one`'s verdict precedence.
fn discarded_verdict(result: Option<&JobResult>) -> String {
    match result {
        None => "no result yet".to_owned(),
        Some(Err(error)) => format!("error result ({error})"),
        Some(Ok((vid, ran))) => {
            let verdict = if let Some(why) = &ran.interrupted {
                format!("interrupted result ({why})")
            } else if ran.cancelled {
                "cancelled result".to_owned()
            } else if ran.refused() {
                "refused result".to_owned()
            } else if !ran.infra_blocked.is_empty() {
                "INFRA-BLOCKED result".to_owned()
            } else if ran.green() {
                "green result".to_owned()
            } else {
                "red result".to_owned()
            };
            format!("{verdict} (v{vid})")
        }
    }
}

/// Whether `result` is a red verdict: a validation that ran to its end and is not green, not
/// refused, not held as INFRA-BLOCKED and not cancelled.
fn plainly_red(result: Option<&JobResult>) -> bool {
    matches!(
        result,
        Some(Ok((_, ran)))
            if !ran.cancelled
                && ran.interrupted.is_none()
                && !ran.refused()
                && ran.infra_blocked.is_empty()
                && !ran.green()
    )
}

/// Cancel the batches after `index`, all built on its tree, and wait for each to stop; their
/// changes go back to the front of `pending`, in order. A result that arrives meanwhile for a
/// batch kept is stored on it.
/// Move probes whose red batch is being dropped out of `kept` into `dropped`:
/// a probe outlives its batch only while the batch itself is kept.
fn follow_dropped_reds(kept: VecDeque<Flight>, dropped: &mut Vec<Flight>) -> VecDeque<Flight> {
    let reds: BTreeSet<u64> = dropped
        .iter()
        .filter(|flight| flight.red_work.is_some())
        .map(|flight| flight.id)
        .collect();
    if reds.is_empty() {
        return kept;
    }
    let mut still: VecDeque<Flight> = VecDeque::new();
    for flight in kept {
        if flight.probe_for.is_some_and(|red| reds.contains(&red)) {
            dropped.push(flight);
        } else {
            still.push_back(flight);
        }
    }
    still
}

fn cut_after(
    flights: &mut VecDeque<Flight>,
    index: usize,
    rx: &mpsc::Receiver<(u64, JobResult)>,
    pending: &mut VecDeque<Vec<i64>>,
) -> Vec<DroppedFlight> {
    let drained: Vec<Flight> = flights.drain(index + 1..).collect();
    // Disjoint roots among the drained are not built on the red batch: they stay.
    let mut cut: Vec<Flight> = Vec::new();
    let mut roots: Vec<Flight> = Vec::new();
    for flight in drained {
        if kept_in_discard(&flight) {
            roots.push(flight);
        } else {
            cut.push(flight);
        }
    }
    let mut roots: VecDeque<Flight> = follow_dropped_reds(roots.into(), &mut cut);
    for flight in &cut {
        flight.cancel.store(true, Ordering::Relaxed);
    }
    let mut waiting: BTreeSet<u64> = cut
        .iter()
        .filter(|flight| flight.result.is_none())
        .map(|flight| flight.id)
        .collect();
    while !waiting.is_empty() {
        match rx.recv() {
            Ok((id, result)) => {
                if waiting.remove(&id) {
                    if let Some(dropped) = cut.iter_mut().find(|flight| flight.id == id) {
                        dropped.result = Some(result);
                    }
                } else if let Some(kept) = flights
                    .iter_mut()
                    .chain(roots.iter_mut())
                    .find(|flight| flight.id == id)
                {
                    kept.result = Some(result);
                }
            }
            Err(_) => break,
        }
    }
    let dropped: Vec<DroppedFlight> = cut
        .iter_mut()
        .map(|flight| DroppedFlight {
            prs: flight.candidate.prs.clone(),
            result: flight.result.take(),
            probe: flight.probe_for.is_some(),
        })
        .collect();
    for flight in cut.into_iter().rev() {
        if flight.probe_for.is_none() {
            pending.push_front(flight.candidate.prs);
        }
    }
    flights.extend(roots);
    dropped
}

/// Detached form of [`discard`] for a stop decision: cancel the dropped
/// batches and return at once instead of waiting for the slowest one to
/// report. Their validation records are already in the report (written by
/// `validate_one`), so a green that finishes later is still kept; the
/// pipeline's thread scope joins the threads, whose runners answer their
/// cancel flags promptly. Rooted flights are kept as in [`discard`].
fn discard_detached(
    flights: &mut VecDeque<Flight>,
    pending: &mut VecDeque<Vec<i64>>,
) -> Vec<DroppedFlight> {
    let mut kept: VecDeque<Flight> = VecDeque::new();
    let mut dropped: Vec<Flight> = Vec::new();
    while let Some(flight) = flights.pop_front() {
        if kept_in_discard(&flight) {
            // Kept, but on a stop its probes are cancelled with the rest: the
            // scope joins their threads before the run ends.
            if flight.probe_for.is_some() {
                flight.cancel.store(true, Ordering::Relaxed);
            }
            kept.push_back(flight);
        } else {
            dropped.push(flight);
        }
    }
    let mut kept = follow_dropped_reds(kept, &mut dropped);
    for flight in &dropped {
        flight.cancel.store(true, Ordering::Relaxed);
    }
    let dropped_records: Vec<DroppedFlight> = dropped
        .iter_mut()
        .map(|flight| DroppedFlight {
            prs: flight.candidate.prs.clone(),
            result: flight.result.take(),
            probe: flight.probe_for.is_some(),
        })
        .collect();
    for flight in dropped.into_iter().rev() {
        if flight.probe_for.is_none() {
            pending.push_front(flight.candidate.prs);
        }
    }
    flights.append(&mut kept);
    dropped_records
}

fn discard(
    flights: &mut VecDeque<Flight>,
    rx: &mpsc::Receiver<(u64, JobResult)>,
    pending: &mut VecDeque<Vec<i64>>,
) -> Vec<DroppedFlight> {
    // A disjoint root is built on the base, not on anything being discarded: it
    // keeps its slot and its validation.
    let mut kept: VecDeque<Flight> = VecDeque::new();
    let mut dropped: Vec<Flight> = Vec::new();
    while let Some(flight) = flights.pop_front() {
        if kept_in_discard(&flight) {
            kept.push_back(flight);
        } else {
            dropped.push(flight);
        }
    }
    let mut kept = follow_dropped_reds(kept, &mut dropped);
    for flight in &dropped {
        flight.cancel.store(true, Ordering::Relaxed);
    }
    let mut waiting: BTreeSet<u64> = dropped
        .iter()
        .filter(|flight| flight.result.is_none())
        .map(|flight| flight.id)
        .collect();
    while !waiting.is_empty() {
        match rx.recv() {
            Ok((id, result)) => {
                if waiting.remove(&id) {
                    if let Some(flight) = dropped.iter_mut().find(|flight| flight.id == id) {
                        flight.result = Some(result);
                    }
                } else if let Some(flight) = kept.iter_mut().find(|flight| flight.id == id) {
                    flight.result = Some(result);
                }
            }
            Err(_) => break,
        }
    }
    let dropped_records: Vec<DroppedFlight> = dropped
        .iter_mut()
        .map(|flight| DroppedFlight {
            prs: flight.candidate.prs.clone(),
            result: flight.result.take(),
            probe: flight.probe_for.is_some(),
        })
        .collect();
    for flight in dropped.into_iter().rev() {
        if flight.probe_for.is_none() {
            pending.push_front(flight.candidate.prs);
        }
    }
    flights.append(&mut kept);
    dropped_records
}

/// Discard only flights whose candidate descends from `ancestor` (their
/// parent chain reaches its tip, directly or transitively in git),
/// regardless of whether general discard would keep them. Probes of a
/// dropped red batch follow it. Every other flight keeps its place and
/// validation.
fn discard_descendants(
    flights: &mut VecDeque<Flight>,
    rx: &mpsc::Receiver<(u64, JobResult)>,
    pending: &mut VecDeque<Vec<i64>>,
    ancestor: &Candidate,
    git: &crate::git::Git,
) -> Vec<DroppedFlight> {
    let mut doomed_tips: BTreeSet<String> = ancestor.prefixes.iter().cloned().collect();
    doomed_tips.insert(ancestor.tip.clone());
    let mut doomed_ids: BTreeSet<u64> = flights
        .iter()
        .filter(|flight| {
            !flight.candidate.parent.is_empty()
                && git
                    .is_ancestor(&ancestor.tip, &flight.candidate.parent)
                    .unwrap_or(false)
        })
        .map(|flight| flight.id)
        .collect();
    loop {
        let mut grew = false;
        for flight in flights.iter() {
            if !doomed_ids.contains(&flight.id) && doomed_tips.contains(&flight.candidate.parent) {
                doomed_ids.insert(flight.id);
                grew = true;
            }
            if doomed_ids.contains(&flight.id) {
                doomed_tips.insert(flight.candidate.tip.clone());
            }
        }
        if !grew {
            break;
        }
    }
    let mut kept: VecDeque<Flight> = VecDeque::new();
    let mut dropped: Vec<Flight> = Vec::new();
    while let Some(flight) = flights.pop_front() {
        if doomed_ids.contains(&flight.id) {
            dropped.push(flight);
        } else {
            kept.push_back(flight);
        }
    }
    let mut kept = follow_dropped_reds(kept, &mut dropped);
    for flight in &dropped {
        flight.cancel.store(true, Ordering::Relaxed);
    }
    let mut waiting: BTreeSet<u64> = dropped
        .iter()
        .filter(|flight| flight.result.is_none())
        .map(|flight| flight.id)
        .collect();
    while !waiting.is_empty() {
        match rx.recv() {
            Ok((id, result)) => {
                if waiting.remove(&id) {
                    if let Some(flight) = dropped.iter_mut().find(|flight| flight.id == id) {
                        flight.result = Some(result);
                    }
                } else if let Some(flight) = kept.iter_mut().find(|flight| flight.id == id) {
                    flight.result = Some(result);
                }
            }
            Err(_) => break,
        }
    }
    let dropped_records: Vec<DroppedFlight> = dropped
        .iter_mut()
        .map(|flight| DroppedFlight {
            prs: flight.candidate.prs.clone(),
            result: flight.result.take(),
            probe: flight.probe_for.is_some(),
        })
        .collect();
    for flight in dropped.into_iter().rev() {
        if flight.probe_for.is_none() {
            pending.push_front(flight.candidate.prs);
        }
    }
    flights.append(&mut kept);
    dropped_records
}

/// A log file's text, with any bytes that are not UTF-8 replaced; `None` when unreadable.
fn read_lossy(path: &std::path::Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The local verdict compare mode records beside a donor's.
fn local_verdict(ran: &Ran) -> crate::donor::Verdict {
    crate::donor::Verdict {
        green: ran.green(),
        refused: ran.refused,
        failed: ran
            .results
            .attributed_failures()
            .iter()
            .map(ToString::to_string)
            .collect(),
        failure_line: String::new(),
    }
}

/// Failure lines an ejection report names, from deciding logs.
fn ejection_failure_lines(logs: &[PathBuf], patterns: &[String]) -> Vec<String> {
    let texts: Vec<String> = logs.iter().filter_map(|log| read_lossy(log)).collect();
    crate::validate::failure_lines(&texts.join("\n"), patterns)
}

/// An accepted receipt read as a local validation's result; the log keeps its tail.
fn receipt_ran(receipt: &crate::donor::Receipt, dir: &std::path::Path) -> Result<Ran, String> {
    let log = dir.join("run.log");
    std::fs::write(
        &log,
        format!(
            "merge-queue: validated by donor {} on {} (full log there: {})\n{}{}",
            receipt.donor.name,
            receipt.donor.host,
            receipt.log_path,
            // The receipt's failure-naming lines ride at the head: the
            // tail below may not hold them (#1198).
            receipt
                .failure_lines
                .iter()
                .map(|line| format!("merge-queue: failure: {line}\n"))
                .collect::<String>(),
            receipt.log_tail
        ),
    )
    .map_err(|error| format!("cannot write {}: {error}", log.display()))?;
    Ok(Ran {
        results: receipt.results.clone(),
        exit: receipt.exit,
        elapsed: Duration::from_millis(receipt.elapsed_ms),
        log,
        cancelled: false,
        interrupted: None,
        handle: None,
        refused: receipt.refused,
        // The validator prints its markers last, so the receipt's log tail carries them.
        flaky_passes: if receipt.refused {
            Vec::new()
        } else {
            crate::validate::flaky_passes(receipt.exit, &receipt.log_tail)
        },
        infra_blocked: if receipt.refused {
            Vec::new()
        } else {
            crate::validate::infra_blocked(receipt.exit, &receipt.log_tail)
        },
        rerun_exempt: if receipt.refused {
            Vec::new()
        } else {
            crate::validate::rerun_exempt(receipt.exit, &receipt.log_tail)
        },
        // A receipt carries no result shapes: a donor's red is never a suspect flake.
        suspect: Vec::new(),
        cannot_execute: None,
        effective_selection: receipt.effective_selection.clone(),
        cpu: receipt.cpu_ms.map(Duration::from_millis),
        donor: Some(format!("{}@{}", receipt.donor.name, receipt.donor.host)),
        early_red: receipt.early_red,
        printed_tool_identity: receipt.ran_tools.clone(),
    })
}

/// Whether `item` waits for its owner's `retry`: escalated, or held for a ruling.
fn held_until_retry(item: &Item) -> bool {
    !item.escalated.is_empty() || !item.hold_verdict.is_empty() || !item.flaky_hold_until.is_empty()
}

/// Wait `delay`, unless `cancel` is set or the process is asked to stop first. Whether the whole
/// delay passed.
fn wait_unless_cancelled(delay: Duration, cancel: &AtomicBool) -> bool {
    let until = Instant::now() + delay;
    loop {
        if cancel.load(Ordering::Relaxed) || crate::interrupt::requested() {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// The validation of the batch `candidate`, with `chosen`'s tests, from `speculation`'s place in
/// the window.
fn batch_job(
    candidate: &Candidate,
    chosen: &Chosen,
    speculation: Option<Speculation>,
    peripheral: bool,
    rooted: bool,
) -> Job {
    Job {
        purpose: "batch",
        mq_purpose: "batch",
        prs: candidate.prs.clone(),
        commit: candidate.tip.clone(),
        parent: candidate.parent.clone(),
        base: candidate.base.clone(),
        speculation,
        selection: chosen.selection.clone(),
        policy: chosen.policy.clone(),
        extra: chosen.extra.clone(),
        peripheral,
        rooted,
    }
}

/// The text after `prefix` on each line of `stdout` that starts with it, trimmed, empty ones
/// dropped.
fn prefixed_lines(stdout: &[u8], prefix: &str) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.strip_prefix(prefix))
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect()
}

/// The last `lines` non-empty lines of a command's combined output, joined for a one-line reason.
fn output_tail(output: &std::process::Output, lines: usize) -> String {
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let kept: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    kept[kept.len().saturating_sub(lines)..].join(" | ")
}

/// Whether green results recorded at exactly `commit` in `validations` cover `selection`:
/// every selected test passed in the latest run at that commit that selected it, and an `all`
/// selection needs a complete run there whose failures were all rerun green there.
/// Whether a persisted item record proves the queue landed `parent`
/// in an earlier run (#1378 mq-trust-base-across-runs).
fn persisted_queue_landing(items: &[Item], parent: &str) -> bool {
    items
        .iter()
        .any(|item| item.status == ItemStatus::Landed && item.landed_as == parent)
}

fn covered_by(validations: &[ValidationRecord], commit: &str, selection: &Selection) -> bool {
    let runs = validations
        .iter()
        .filter(|v| v.commit == commit && !v.cancelled && !v.refused);
    let mut complete = false;
    let mut complete_blocked = false;
    let mut failing: BTreeSet<TestId> = BTreeSet::new();
    let mut passed: BTreeSet<TestId> = BTreeSet::new();
    for run in runs {
        let failed = run.failed();
        // A red run that is unattributed, or that names no failed test, proves only its exit
        // status: red covers nothing.
        let blind_red = !run.green() && (run.results.unattributed || failed.is_empty());
        if run.selection.is_all() {
            complete = true;
            complete_blocked = blind_red;
            failing = failed.iter().cloned().collect();
            passed.clear();
            continue;
        }
        for test in run.selection.tests().into_iter().flatten() {
            if blind_red
                || failed
                    .iter()
                    .any(|f| f == test || f.step == test.step && test.case.is_none())
            {
                failing.insert(test.clone());
                passed.remove(test);
            } else {
                failing.retain(|f| !(f == test || (test.case.is_none() && f.step == test.step)));
                passed.insert(test.clone());
            }
        }
    }
    match selection {
        Selection::All => complete && !complete_blocked && failing.is_empty(),
        Selection::Tests(tests) => tests.iter().all(|test| {
            passed
                .iter()
                .any(|p| p == test || (p.case.is_none() && p.step == test.step))
                || (complete && !complete_blocked && !failing.iter().any(|f| f.step == test.step))
        }),
    }
}

/// Tests a run did not see pass (skipped, errored, failed). No synthetic
/// IDs exist to filter out: unattributed `all` runs record no per-test IDs.
fn not_passed(ran: &Ran) -> BTreeSet<TestId> {
    ran.results
        .results
        .iter()
        .filter(|(_, outcome)| **outcome != Outcome::Pass)
        .map(|(id, _)| id.clone())
        .collect()
}

/// Most validations whose intervals overlap at one instant.
fn max_concurrent(validations: &[ValidationRecord]) -> usize {
    let mut edges: Vec<(u64, i32)> = Vec::new();
    for v in validations {
        edges.push((v.start_ms, 1));
        edges.push((v.start_ms + v.elapsed_ms, -1));
    }
    edges.sort_by_key(|(at, delta)| (*at, *delta));
    let mut current = 0i32;
    let mut best = 0i32;
    for (_, delta) in edges {
        current += delta;
        best = best.max(current);
    }
    best.max(0) as usize
}

fn list(prs: &[i64]) -> String {
    if prs.is_empty() {
        return "(nothing)".to_owned();
    }
    prs.iter()
        .map(|pr| format!("#{pr}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn ids(tests: &[TestId]) -> String {
    tests
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Failed results as `id (outcome, 42ms[, log])`, in ID order.
pub fn format_failed_results(results: &[TestResult]) -> String {
    results
        .iter()
        .map(|r| {
            let mut text = match r.duration_ms {
                Some(ms) => format!("{} ({}, {}ms)", r.id, r.outcome.as_str(), ms),
                None => format!("{} ({})", r.id, r.outcome.as_str()),
            };
            if let Some(log) = &r.log {
                text.push_str(&format!(" log:{log}"));
            }
            text
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Outcome counts as `pass=2, fail=1`, in outcome order.
pub fn format_outcome_counts(results: &TestResults) -> String {
    results
        .counts()
        .iter()
        .map(|(outcome, count)| format!("{}={count}", outcome.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Render a run report for people.
pub fn render_report(report: &RunReport) -> String {
    let mut out = format!(
        "# merge-queue {} {}\n\nBase {} -> {}. Wall {:.0}s, validation time {:.0}s, {} validation(s), at most {} at once, {:.1} changes/hour.\n",
        report.mode,
        report.run,
        short(&report.base_start),
        short(&report.base_end),
        report.wall_s,
        report.validation_s,
        report.validations.len(),
        report.max_concurrent,
        report.prs_per_hour
    );
    if report.mode == "shadow" {
        out.push_str(
            "\nShadow mode: landings below are simulated on a private base; \
             the real base and item statuses are unchanged.\n",
        );
    }
    if !report.stopped.is_empty() {
        out.push_str(&format!("\n**Stopped:** {}\n", report.stopped));
    }
    if !report.recount_skips.is_empty() {
        out.push_str("\n## Skipped at construction (still queued)\n\n");
        for skip in &report.recount_skips {
            out.push_str(&format!("- #{}: {}\n", skip.pr, skip.reason));
        }
    }
    if !report.pin_decreases.is_empty() {
        out.push_str("\n## Declared pin decreases\n\n");
        for decrease in &report.pin_decreases {
            out.push_str(&format!(
                "- #{}: `{}` (occurrence {}) down {}: {}\n",
                decrease.pr, decrease.pin, decrease.occurrence, decrease.amount, decrease.reason
            ));
        }
    }
    if !report.pin_removals.is_empty() {
        out.push_str("\n## Declared pin removals\n\n");
        for removal in &report.pin_removals {
            out.push_str(&format!(
                "- #{}: `{}` removed {}: {}\n",
                removal.pr, removal.pattern, removal.removed, removal.reason
            ));
        }
    }
    if !report.pin_retirements.is_empty() {
        out.push_str("\n## Declared pin retirements\n\n");
        for retirement in &report.pin_retirements {
            out.push_str(&format!("- #{}: {}\n", retirement.pr, retirement.reason));
        }
    }
    if !report.pin_resolutions.is_empty() {
        out.push_str("\n## Pin resolutions\n\n");
        for resolution in &report.pin_resolutions {
            out.push_str(&format!(
                "- #{}: {}\n",
                resolution.pr,
                resolution.describe()
            ));
        }
    }
    if !report.would_validate.is_empty() {
        out.push_str("\n## Would validate\n\n");
        for would in &report.would_validate {
            out.push_str(&format!(
                "- {} at `{}`: {} ({})\n",
                list(&would.prs),
                short(&would.commit),
                would.selection.summary(),
                would.policy
            ));
        }
    }
    out.push_str("\n## Landed\n\n");
    if report.landed.is_empty() {
        out.push_str("Nothing.\n");
    }
    for landed in &report.landed {
        out.push_str(&format!(
            "- {} at `{}`: {} ({}, policy {})",
            list(&landed.prs),
            short(&landed.tip),
            landed.claim.selection.summary(),
            landed.claim.scope.as_str(),
            landed.claim.policy
        ));
        if !landed.flaky.is_empty() {
            out.push_str(&format!(
                "; flaky: {}",
                ids(&landed.flaky.iter().cloned().collect::<Vec<_>>())
            ));
        }
        if !landed.note.is_empty() {
            out.push_str(&format!("; {}", landed.note));
        }
        out.push('\n');
    }
    if !report.regenerated.is_empty() {
        out.push_str("\n## Regenerated\n\n");
        for regen in &report.regenerated {
            out.push_str(&format!(
                "- #{}: {} at `{}`{}\n",
                regen.pr,
                if regen.rewritten.is_empty() {
                    "already current".to_owned()
                } else {
                    regen.rewritten.join(", ")
                },
                short(&regen.commit),
                if regen.conflicted.is_empty() {
                    String::new()
                } else {
                    format!(" (conflicted: {})", regen.conflicted.join(", "))
                }
            ));
        }
    }
    if !report.ejected.is_empty() {
        out.push_str("\n## Ejected\n\n");
        for ejection in &report.ejected {
            let classes = if ejection.classes.is_empty() {
                String::new()
            } else {
                format!("; {}", ejection.classes.join(", "))
            };
            out.push_str(&format!(
                "- #{} ({}{classes}): {}\n",
                ejection.pr, ejection.kind, ejection.reason
            ));
            if !ejection.failed.is_empty() {
                // Prefer persisted outcomes/durations from the deciding
                // validations over the bare IDs on the ejection.
                let enriched: Vec<TestResult> = ejection
                    .failed
                    .iter()
                    .map(|id| {
                        report
                            .validations
                            .iter()
                            .rev()
                            .find_map(|v| v.results.result(id))
                            .unwrap_or(TestResult {
                                id: id.clone(),
                                outcome: Outcome::Fail,
                                duration_ms: None,
                                log: None,
                            })
                    })
                    .collect();
                out.push_str(&format!("  failed: {}\n", format_failed_results(&enriched)));
            }
        }
    }
    if !report.deferred.is_empty() {
        out.push_str("\n## Deferred (validation refused, still queued)\n\n");
        for deferred in &report.deferred {
            out.push_str(&format!(
                "- {}: {}; retry after {}\n",
                list(&deferred.prs),
                deferred.reason,
                deferred.retry_after
            ));
        }
    }
    if !report.requeued.is_empty() {
        out.push_str(&format!(
            "\nReturned to the queue: {}\n",
            list(&report.requeued)
        ));
    }
    if !report.obligations.is_empty() {
        out.push_str(&format!(
            "\n{} focused landing(s) owe a complete run (`merge-queue widen`): {}\n",
            report.obligations.len(),
            report.obligations.join(", ")
        ));
    }
    out.push_str("\n## Validations\n\n| # | purpose | changes | commit | selection | result | start s | seconds |\n|---|---|---|---|---|---|---|---|\n");
    for v in &report.validations {
        let counts = format_outcome_counts(&v.results);
        let counts = if counts.is_empty() {
            String::new()
        } else {
            format!(" [{counts}]")
        };
        let unattributed = if v.results.unattributed {
            " (unattributed)"
        } else {
            ""
        };
        let result = if v.cancelled {
            format!("cancelled{counts}{unattributed}")
        } else if v.refused {
            format!("refused (retry later){counts}{unattributed}")
        } else if v.green() {
            format!("green{counts}{unattributed}")
        } else if v.failed_results().is_empty() {
            format!(
                "red{counts}{unattributed}: {}",
                crate::validate::NO_RECORDED_RESULT
            )
        } else if v.classes.is_empty() {
            format!(
                "red{counts}{unattributed}: {}",
                format_failed_results(&v.failed_results())
            )
        } else {
            format!(
                "red{counts}{unattributed}: {} ({})",
                format_failed_results(&v.failed_results()),
                v.classes.join(", ")
            )
        };
        out.push_str(&format!(
            "| {} | {} | {} | `{}` | {} ({}) | {} | {:.1} | {:.1} |\n",
            v.id,
            v.purpose,
            list(&v.prs),
            short(&v.commit),
            v.selection.summary(),
            v.policy,
            result,
            v.start_ms as f64 / 1000.0,
            v.elapsed_ms as f64 / 1000.0
        ));
    }
    out
}

/// The `widen` command: one complete run on the base, outside a queue run. It needs a
/// validator but no land driver.
pub fn widen(state: &State) -> Result<RunReport, String> {
    let mut runner = Runner::new(
        state,
        RunOptions {
            dry_run: true,
            depth: Some(1),
            ..RunOptions::default()
        },
    )?;
    // Constructed as a dry run only to skip the land-driver check; widening is real.
    runner.options.dry_run = false;
    lock(&runner.report).mode = "widen".to_owned();
    let result = runner.widen();
    let report = runner.finish(match &result {
        Ok(()) => String::new(),
        Err(error) => format!("error: {error}"),
    })?;
    result.map(|()| report)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn a_chatty_teardown_receipt_reaches_ejection_failure_lines() {
        // #1066: full log -> receipt fields -> receipt_ran log -> the
        // exact extraction the ejection report uses.
        let mut log =
            "FAILED node-1 test_a\nthread panicked at src/a.rs:9: boom\nAssertionError: nope\n"
                .to_owned();
        log.push_str(&"ABORT teardown line\n".repeat(1000));
        let receipt = crate::donor::Receipt {
            exit: Some(1),
            failure_lines: crate::validate::failure_lines(&log, &[]),
            log_tail: crate::validate::log_tail(&log, 16 * 1024).to_owned(),
            ..crate::donor::Receipt::default()
        };
        assert!(!receipt.log_tail.contains("FAILED"));
        let dir = std::env::temp_dir().join(format!("mq-receipt-1066-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ran = receipt_ran(&receipt, &dir).unwrap();
        let lines = ejection_failure_lines(std::slice::from_ref(&ran.log), &[]);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("FAILED node-1 test_a")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("panicked at src/a.rs:9")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("AssertionError: nope")),
            "{lines:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn record(results: TestResults, exit: Option<i32>) -> ValidationRecord {
        ValidationRecord {
            id: 1,
            purpose: "batch".to_owned(),
            prs: vec![7],
            commit: "c".repeat(40),
            selection: Selection::All,
            policy: "all".to_owned(),
            extra: BTreeSet::new(),
            results,
            exit,
            log: PathBuf::from("validations/0001-batch/run.log"),
            refused: false,
            cancelled: false,
            classes: vec![],
            start_ms: 0,
            elapsed_ms: 10,
            dir: PathBuf::from("validations/0001-batch"),
            parent: String::new(),
            speculation: None,
            cpu_ms: None,
            donor: None,
            early_red: false,
        }
    }

    #[test]
    fn transient_push_errors_exclude_non_fast_forward() {
        assert!(transient_push_error(
            "remote: fatal error in commit_refs while verifying commit graph"
        ));
        assert!(transient_push_error(
            "! [remote rejected] main (hook declined)"
        ));
        assert!(transient_push_error("error: RPC failed; HTTP 503"));
        assert!(transient_push_error("Connection reset by peer"));
        assert!(!transient_push_error(
            "! [remote rejected] main -> main (non-fast-forward)"
        ));
        assert!(!transient_push_error("permission denied"));
    }

    #[test]
    fn push_classifier_names_each_message_family() {
        // Transient: remote faults and SSH/proxy transport errors.
        for error in [
            "remote: fatal error in commit_refs while verifying commit graph",
            "error: RPC failed; HTTP 503",
            "kex_exchange_identification: banner line contains invalid characters",
            "banner exchange: Connection to UNKNOWN port 65535: invalid format",
            "ssh: connect to host github.com port 22: Connection timed out",
            "Connection closed by remote host",
            "kex_exchange_identification: banner exchange: fatal: Could not read from remote repository.",
        ] {
            assert_eq!(classify_push(error), PushFailure::Transient, "{error}");
            assert!(transient_push_error(error), "{error}");
        }
        // Permanent: repository rule violations, even with transport noise.
        for error in [
            "remote: error: GH013: Repository rule violations found for refs/heads/main",
            "! [remote rejected] main (push declined due to repository rule violations)",
            "GH013 banner exchange: Repository rule violations",
        ] {
            assert_eq!(classify_push(error), PushFailure::Permanent, "{error}");
            assert!(!transient_push_error(error), "{error}");
        }
        assert_eq!(
            push_rule_line(
                "remote: error: GH013: Repository rule violations found\nremote: - This branch must not contain merge commits. Found 1 violation"
            )
            .as_deref(),
            Some("This branch must not contain merge commits. Found 1 violation")
        );
        // Unknown: no retry, no blame.
        for error in [
            "! [remote rejected] main -> main (non-fast-forward)",
            "permission denied",
            "fatal: Could not read from remote repository.",
        ] {
            assert_eq!(classify_push(error), PushFailure::Unknown, "{error}");
        }
    }

    #[test]
    fn validation_record_round_trip_keeps_sparse_results() {
        let mut results = TestResults::default();
        results.record(TestResult {
            id: TestId::step("a"),
            outcome: Outcome::Fail,
            duration_ms: Some(42),
            log: Some("logs/a.log".to_owned()),
        });
        results.record(TestResult {
            id: TestId::step("b"),
            outcome: Outcome::Pass,
            duration_ms: Some(3),
            log: None,
        });
        let rec = record(results, Some(1));
        assert!(!rec.green());
        assert_eq!(rec.failed(), vec![TestId::step("a")]);
        let json = serde_json::to_string(&rec).unwrap();
        // `results` is the persisted truth; serialized `green` is derived.
        assert!(json.contains("\"results\""), "{json}");
        let back: ValidationRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.results, rec.results);
        assert_eq!(back.exit, Some(1));
        assert_eq!(back.log, rec.log);
        assert_eq!(back.failed_results()[0].duration_ms, Some(42));
        assert_eq!(back.failed_results()[0].log.as_deref(), Some("logs/a.log"));
    }

    fn results_of(outcomes: &[(&str, Outcome)]) -> TestResults {
        let mut results = TestResults::default();
        for (id, outcome) in outcomes {
            results.record(TestResult {
                id: TestId::step(*id),
                outcome: *outcome,
                duration_ms: None,
                log: None,
            });
        }
        results
    }

    #[test]
    fn a_red_run_that_names_no_failed_test_covers_nothing() {
        let commit = "c".repeat(40);
        let a = Selection::of([TestId::step("a")]);
        // Red, with every reported test passed or skipped: only the exit status is known.
        let blind = record(
            results_of(&[("a", Outcome::Pass), ("b", Outcome::Skip)]),
            Some(4),
        );
        assert!(!covered_by(
            std::slice::from_ref(&blind),
            &commit,
            &Selection::All
        ));
        assert!(!covered_by(std::slice::from_ref(&blind), &commit, &a));
        let probe = ValidationRecord {
            selection: a.clone(),
            ..blind.clone()
        };
        assert!(!covered_by(&[probe], &commit, &a));
        // A red run that names its failure still covers the tests of other steps.
        let named = record(
            results_of(&[("a", Outcome::Pass), ("b", Outcome::Fail)]),
            Some(1),
        );
        assert!(!covered_by(
            std::slice::from_ref(&named),
            &commit,
            &Selection::All
        ));
        assert!(covered_by(&[named], &commit, &a));
        // A green run covers, and a later blind red at the same commit takes that back.
        let green = record(results_of(&[("a", Outcome::Pass)]), Some(0));
        assert!(covered_by(
            std::slice::from_ref(&green),
            &commit,
            &Selection::All
        ));
        assert!(!covered_by(&[green, blind], &commit, &Selection::All));
    }

    #[test]
    fn unattributed_record_has_empty_failed_set_and_flag() {
        let results = TestResults {
            unattributed: true,
            ..TestResults::default()
        };
        let rec = record(results, Some(1));
        assert!(rec.failed().is_empty());
        assert!(rec.results.unattributed);
        let text = render_report(&RunReport {
            validations: vec![rec],
            ..RunReport::default()
        });
        assert!(text.contains("(unattributed)"), "{text}");
    }

    #[test]
    fn report_renders_counts_failed_details_and_ejected_failed() {
        let mut results = TestResults::default();
        results.record(TestResult {
            id: TestId::step("a"),
            outcome: Outcome::Fail,
            duration_ms: Some(42),
            log: None,
        });
        results.record(TestResult {
            id: TestId::step("b"),
            outcome: Outcome::Pass,
            duration_ms: None,
            log: None,
        });
        let rec = record(results, Some(1));
        let report = RunReport {
            validations: vec![rec],
            ejected: vec![Ejection {
                pr: 7,
                kind: "failed-tests".to_owned(),
                reason: "a fail".to_owned(),
                failed: vec![TestId::step("a")],
                classes: vec![],
                report: PathBuf::from("ejections/7.md"),
                found_by: None,
            }],
            ..RunReport::default()
        };
        let text = render_report(&report);
        assert!(text.contains("pass=1"), "{text}");
        assert!(text.contains("fail=1"), "{text}");
        assert!(text.contains("a (fail, 42ms)"), "{text}");
        // Ejected section lists the failed tests, not only the reason.
        let ejected = text.split("## Ejected").nth(1).unwrap();
        assert!(ejected.contains("failed: a (fail, 42ms)"), "{ejected}");
    }

    #[test]
    fn discharge_green_is_derived_not_stored() {
        let discharge = Discharge {
            at: "2026-01-01T00:00:00Z".to_owned(),
            commit: "c".repeat(40),
            exit: Some(1),
            results: {
                let mut r = TestResults::default();
                r.record(TestResult {
                    id: TestId::step("a"),
                    outcome: Outcome::Fail,
                    duration_ms: Some(9),
                    log: None,
                });
                r
            },
            validation_id: Some(3),
        };
        assert!(!discharge.green());
        assert_eq!(discharge.failed_ids(), vec![TestId::step("a")]);
        let json = serde_json::to_string(&discharge).unwrap();
        // Failed tests are embedded with outcomes, and the widen record is
        // referenced; `green` in the JSON is derived from `results`.
        assert!(json.contains("\"outcome\":\"fail\""), "{json}");
        assert!(json.contains("\"validation_id\":3"), "{json}");
    }

    #[test]
    fn a_prefix_flight_claims_under_its_planned_batch() {
        // #1196 front-starve: speculative prefix flights of one planned
        // batch claim under that batch's index; exact batches match
        // directly, and non-batch jobs keep no index (age order).
        let batches = vec![vec![10, 11, 12], vec![13]];
        let job = |purpose: &'static str, prs: Vec<i64>| Job {
            purpose,
            mq_purpose: purpose,
            prs,
            commit: "c".repeat(40),
            parent: "b".repeat(40),
            base: "b".repeat(40),
            speculation: None,
            selection: Selection::All,
            policy: "all".to_owned(),
            extra: BTreeSet::new(),
            peripheral: false,
            rooted: false,
        };
        assert_eq!(plan_index_for(&batches, &job("batch", vec![10])), Some(0));
        assert_eq!(
            plan_index_for(&batches, &job("batch", vec![10, 11])),
            Some(0)
        );
        assert_eq!(
            plan_index_for(&batches, &job("batch", vec![10, 11, 12])),
            Some(0)
        );
        assert_eq!(plan_index_for(&batches, &job("batch", vec![13])), Some(1));
        assert_eq!(plan_index_for(&batches, &job("probe", vec![10])), None);
        assert_eq!(plan_index_for(&batches, &job("batch", vec![99])), None);
    }

    #[test]
    fn refusal_backoff_doubles_and_caps() {
        assert_eq!(refusal_backoff(0, 2), Duration::from_secs(2));
        assert_eq!(refusal_backoff(1, 2), Duration::from_secs(4));
        assert_eq!(refusal_backoff(2, 2), Duration::from_secs(8));
        assert_eq!(refusal_backoff(10, 2), Duration::from_secs(60));
        assert_eq!(refusal_backoff(0, 0), Duration::ZERO);
        assert_eq!(refusal_backoff(3, 0), Duration::ZERO);
    }

    #[test]
    fn a_stop_request_with_no_result_pending_exits_the_poll_promptly() {
        // SIGTERM while flights are in progress and no result ever
        // arrives: the timeout branch of the result poll must honour the
        // stop flag at the next poll, not wait for a result.
        let (_tx, rx) = mpsc::channel::<u32>();
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        assert_eq!(
            wait_for_result_stoppable(&rx, Duration::from_millis(10), || stop
                .load(Ordering::SeqCst))
            .unwrap(),
            None,
            "a plain timeout is not a stop"
        );
        stop.store(true, Ordering::SeqCst);
        let stopped = wait_for_result_stoppable(&rx, Duration::from_millis(10), || {
            stop.load(Ordering::SeqCst)
        });
        let error = stopped.expect_err("a stop request ends the poll");
        assert!(error.contains("stop request"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the poll exits promptly, took {:?}",
            started.elapsed()
        );
    }

    fn singleton_candidate() -> Candidate {
        Candidate {
            prs: vec![7],
            parent: "b".repeat(40),
            tip: "c".repeat(40),
            prefixes: vec!["c".repeat(40)],
            base: "b".repeat(40),
        }
    }

    /// A probe that passed every selected test but exited non-zero (its
    /// receipt did not qualify): inconclusive by observation (#1379).
    fn unqualified_pass_ran(exit: i32) -> Ran {
        let mut ran = probe_ran(None);
        ran.exit = Some(exit);
        ran
    }

    /// A probe that observed only a missing test: no pass, no failure.
    fn missing_probe_ran() -> Ran {
        let mut ran = probe_ran(None);
        let mut results = TestResults::default();
        results.record(TestResult {
            id: TestId::step("t"),
            outcome: Outcome::Missing,
            duration_ms: None,
            log: None,
        });
        ran.results = results;
        ran.exit = Some(0);
        ran
    }

    fn probe_ran(failed_test: Option<&str>) -> Ran {
        let mut results = TestResults::default();
        if let Some(test) = failed_test {
            results.record(TestResult {
                id: TestId::step(test),
                outcome: Outcome::Fail,
                duration_ms: None,
                log: None,
            });
        } else {
            results.record(TestResult {
                id: TestId::step("t"),
                outcome: Outcome::Pass,
                duration_ms: None,
                log: None,
            });
        }
        Ran {
            results,
            exit: Some(if failed_test.is_some() { 1 } else { 0 }),
            elapsed: Duration::ZERO,
            log: PathBuf::new(),
            cancelled: false,
            interrupted: None,
            handle: None,
            refused: false,
            flaky_passes: Vec::new(),
            infra_blocked: Vec::new(),
            rerun_exempt: failed_test
                .map(|test| vec![TestId::step(test)])
                .unwrap_or_default(),
            suspect: Vec::new(),
            cannot_execute: None,
            effective_selection: None,
            cpu: None,
            donor: None,
            early_red: false,
            printed_tool_identity: BTreeMap::new(),
        }
    }

    #[test]
    fn trust_base_on_a_direct_push_base_probes_before_blaming_a_singleton() {
        // #1187 mq-singleton-eject: trust_base with no queue landing and no
        // recorded green is no evidence, so no Found verdict is decided and
        // prefix 0 is probed first.
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let mut search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            true,
            true,
            BaseEvidence::default(),
        );
        assert!(!search.base_synthetic);
        assert!(search.verdict().is_none());
        assert!(search.probe_points(1).contains(&0));
        // The base fails the same test alone: the base is red, not the change.
        let verdict = search
            .record(&[0], vec![Ok((1, probe_ran(Some("t"))))], true)
            .unwrap();
        assert!(verdict.is_none());
        assert!(matches!(search.verdict(), Some(Culprit::BaseRed(_, _))));
    }

    #[test]
    fn trust_base_on_a_direct_push_base_ejects_only_after_a_passing_probe() {
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let mut search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            true,
            true,
            BaseEvidence::default(),
        );
        assert!(search.verdict().is_none());
        let verdict = search
            .record(&[0], vec![Ok((1, probe_ran(None)))], true)
            .unwrap();
        assert!(verdict.is_none());
        assert!(matches!(
            search.verdict(),
            Some(Culprit::Found { index: 0, .. })
        ));
        assert!(!search.base_synthetic);
        assert!(!search.base_queue_landing);
    }

    #[test]
    fn deterministic_singleton_ejects_when_base_probe_passed_unqualified() {
        // #1379 mq-unknown-probe-singleton: the base probe passed every
        // selected test but exited 4 (receipt unqualified); the singleton's
        // deterministic red is still blamed on the singleton.
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let mut search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            false,
            true,
            BaseEvidence::default(),
        );
        let verdict = search
            .record(&[0], vec![Ok((1, unqualified_pass_ran(4)))], true)
            .unwrap();
        assert!(verdict.is_none());
        assert!(matches!(
            search.verdict(),
            Some(Culprit::Found { index: 0, .. })
        ));
        assert_eq!(search.base_probe_unqualified, Some(4));
    }

    #[test]
    fn probe_purposes_split_base_candidate_and_interior() {
        // #1377 mq-validator-purpose-env: only prefix 0 is the base
        // probe; the whole candidate is never the base probe, so no
        // landing-evidence run carries the base-probe purpose.
        assert_eq!(probe_mq_purpose(0, 1), "base-probe");
        assert_eq!(probe_mq_purpose(1, 1), "candidate-probe");
        assert_eq!(probe_mq_purpose(0, 3), "base-probe");
        assert_eq!(probe_mq_purpose(1, 3), "probe");
        assert_eq!(probe_mq_purpose(2, 3), "probe");
        assert_eq!(probe_mq_purpose(3, 3), "candidate-probe");
    }

    #[test]
    fn a_rerun_handle_serves_only_a_probe_of_the_tests_that_failed() {
        // #3253 hosted-flake-conditions: the documented runner answers a
        // handle by rerunning only that run's failures, so handing one to
        // any other job at the commit would shrink what that job runs.
        let job = |purpose: &'static str, selection: Selection| Job {
            purpose,
            mq_purpose: purpose,
            prs: vec![7],
            commit: "c".repeat(40),
            parent: "b".repeat(40),
            base: "b".repeat(40),
            speculation: None,
            selection,
            policy: "all".to_owned(),
            extra: BTreeSet::new(),
            peripheral: false,
            rooted: false,
        };
        let tests = |ids: &[&str]| Selection::of(ids.iter().map(|id| TestId::parse(id).unwrap()));
        let dir = PathBuf::from("validations/0001-batch");
        let mut red = probe_ran(Some("b"));
        red.results.record(TestResult {
            id: TestId::step("c"),
            outcome: Outcome::Fail,
            duration_ms: None,
            log: None,
        });
        red.handle = Some("run-1".to_owned());
        let handle = RerunHandle::of(&Selection::All, &red, &dir).unwrap();
        assert!(handle.serves(&job("probe", tests(&["b", "c"]))));
        assert!(handle.serves(&job("probe", tests(&["b"]))));
        // A failed whole step covers a case inside it.
        assert!(handle.serves(&job("probe", tests(&["b::case"]))));
        // The same commit as a batch, a remainder or a widening run still
        // owes its whole selection.
        for purpose in ["batch", "remainder", "widen"] {
            assert!(!handle.serves(&job(purpose, Selection::All)), "{purpose}");
            assert!(!handle.serves(&job(purpose, tests(&["b"]))), "{purpose}");
        }
        // A probe of more than this run failed would lose the rest.
        assert!(!handle.serves(&job("probe", Selection::All)));
        assert!(!handle.serves(&job("probe", tests(&["b", "d"]))));
        assert!(!handle.serves(&job("probe", tests(&[]))));

        // Nothing but a red run leaves a handle, so a later green or a
        // cancelled speculative run can't replace the one being confirmed.
        let mut green = probe_ran(None);
        green.handle = Some("run-2".to_owned());
        assert!(RerunHandle::of(&Selection::All, &green, &dir).is_none());
        for spoil in [
            |ran: &mut Ran| ran.cancelled = true,
            |ran: &mut Ran| ran.refused = true,
            |ran: &mut Ran| ran.handle = None,
        ] {
            let mut ran = probe_ran(Some("b"));
            ran.handle = Some("run-3".to_owned());
            spoil(&mut ran);
            assert!(RerunHandle::of(&Selection::All, &ran, &dir).is_none());
        }

        // An unattributed red names no failed test, and its search reruns
        // the selection it was asked for: that exact probe, and no other.
        let mut unattributed = probe_ran(None);
        unattributed.exit = Some(1);
        unattributed.results.unattributed = true;
        unattributed.handle = Some("run-4".to_owned());
        let handle = RerunHandle::of(&Selection::All, &unattributed, &dir).unwrap();
        assert!(handle.serves(&job("probe", Selection::All)));
        assert!(!handle.serves(&job("probe", tests(&["b"]))));
        assert!(!handle.serves(&job("batch", Selection::All)));
        let handle = RerunHandle::of(&tests(&["b", "c"]), &unattributed, &dir).unwrap();
        assert!(handle.serves(&job("probe", tests(&["b", "c"]))));
        assert!(!handle.serves(&job("probe", tests(&["b"]))));
    }

    #[test]
    fn inconclusive_texts_name_what_the_probe_observed() {
        // #1380 mq-probe-pass-stop-text: each inconclusive probe gets
        // the text for what it actually observed.
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let text = |ran: Ran| -> String {
            let mut search = CulpritSearch::new(
                &candidate,
                &focus,
                &failed,
                false,
                false,
                true,
                BaseEvidence::default(),
            );
            match search.record(&[0], vec![Ok((1, ran))], true).unwrap() {
                Some(Culprit::Inconclusive(detail)) => detail,
                _ => panic!("expected an inconclusive verdict"),
            }
        };
        // All selected passed, exit unqualified: never "no pass".
        let all_pass = text(unqualified_pass_ran(4));
        assert!(
            all_pass.contains("passed every selected test but exited 4"),
            "{all_pass}"
        );
        assert!(!all_pass.contains("no pass"), "{all_pass}");
        // Missing/skipped only.
        let missing = text(missing_probe_ran());
        assert!(
            missing.contains("observed only missing/skipped tests"),
            "{missing}"
        );
        // Empty red: no recorded result at all.
        let mut empty = probe_ran(None);
        empty.results = TestResults::default();
        empty.exit = Some(1);
        let empty_text = text(empty);
        assert!(
            empty_text.contains("no recorded test result"),
            "{empty_text}"
        );
    }

    #[test]
    fn nondeterministic_singleton_stays_inconclusive_on_unqualified_probe() {
        // Same probe, but the batch red was not deterministic: no ejection.
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let mut search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            false,
            false,
            true,
            BaseEvidence::default(),
        );
        let verdict = search
            .record(&[0], vec![Ok((1, unqualified_pass_ran(4)))], true)
            .unwrap();
        assert!(matches!(verdict, Some(Culprit::Inconclusive(_))));
        assert_eq!(search.base_probe_unqualified, None);
    }

    #[test]
    fn deterministic_singleton_stays_inconclusive_on_missing_only_probe() {
        // A missing-only probe observed no pass at all: still inconclusive
        // even for a deterministic singleton.
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let mut search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            false,
            true,
            BaseEvidence::default(),
        );
        let verdict = search
            .record(&[0], vec![Ok((1, missing_probe_ran()))], true)
            .unwrap();
        assert!(matches!(verdict, Some(Culprit::Inconclusive(_))));
    }

    #[test]
    fn unqualified_base_probe_does_not_blame_in_a_multi_change_batch() {
        // The all-pass unqualified shortcut is singleton-only.
        let candidate = Candidate {
            prs: vec![7, 8],
            parent: "b".repeat(40),
            tip: "d".repeat(40),
            prefixes: vec!["c".repeat(40), "d".repeat(40)],
            base: "b".repeat(40),
        };
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let mut search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            false,
            true,
            BaseEvidence::default(),
        );
        let verdict = search
            .record(&[0], vec![Ok((1, unqualified_pass_ran(4)))], true)
            .unwrap();
        assert!(matches!(verdict, Some(Culprit::Inconclusive(_))));
    }

    #[test]
    fn a_queue_landed_base_is_still_trusted_without_a_probe() {
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            true,
            true,
            BaseEvidence {
                queue_landing: true,
                recorded_green: false,
            },
        );
        assert!(search.base_synthetic);
        assert!(search.base_queue_landing);
        assert!(matches!(
            search.verdict(),
            Some(Culprit::Found { index: 0, .. })
        ));
    }

    #[test]
    fn a_recorded_green_on_the_base_is_measured_evidence() {
        let candidate = singleton_candidate();
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let focus = Selection::of(failed.iter().cloned());
        let search = CulpritSearch::new(
            &candidate,
            &focus,
            &failed,
            true,
            true,
            true,
            BaseEvidence {
                queue_landing: false,
                recorded_green: true,
            },
        );
        assert!(!search.base_synthetic);
        assert!(matches!(
            search.verdict(),
            Some(Culprit::Found { index: 0, .. })
        ));
    }

    #[test]
    fn disjoint_batches_failing_the_same_test_mark_the_base_suspect() {
        let failed: BTreeSet<TestId> = [TestId::step("t")].into_iter().collect();
        let other: BTreeSet<TestId> = [TestId::step("u")].into_iter().collect();
        let sightings = vec![BaseSighting {
            parent: "b".repeat(40),
            prs: vec![7],
            failed: failed.clone(),
        }];
        // Disjoint, same base, same test: suspect.
        assert_eq!(
            disjoint_shared_failure(&sightings, &"b".repeat(40), &[8], &failed),
            failed
        );
        // Same batch never matches itself.
        assert!(disjoint_shared_failure(&sightings, &"b".repeat(40), &[7], &failed).is_empty());
        // A different test or a different base never matches.
        assert!(disjoint_shared_failure(&sightings, &"b".repeat(40), &[8], &other).is_empty());
        assert!(disjoint_shared_failure(&sightings, &"d".repeat(40), &[8], &failed).is_empty());
        // Overlapping batches are not disjoint.
        let overlapping = vec![BaseSighting {
            parent: "b".repeat(40),
            prs: vec![7, 8],
            failed: failed.clone(),
        }];
        assert!(disjoint_shared_failure(&overlapping, &"b".repeat(40), &[8], &failed).is_empty());
    }
}
