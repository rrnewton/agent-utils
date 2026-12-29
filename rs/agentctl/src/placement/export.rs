//! The reaper's export (design section 8): windows and attempts, the durable writes W0 to W4,
//! the receipt check and its answer table, the ask counters, the due rule, and the journal
//! harvest. One window is one pass of re-quiesce, capture and call bounded by one deadline; an
//! attempt is one call under its own id, and an id is never called twice.

use super::census::{ExportState, RescueState};
use super::channel::{
    is_unknown_assignment, Actor, Auth, ChannelError, Destination, EmptyRescue, ExportReceipt,
    ExportRequest, FileFacts, OperationsReport, OutputKind, ReceiptStatus, RescueRequirement,
    SPENT_NAME,
};
use super::clock::{Clock, ManualClock};
use super::host::is_abandoned;
use super::lease::Lease;
use super::nodefiles::{
    load, save, Credential, Declaration, HarvestCredential, NodeRow, HARVEST_CREDENTIAL,
    NODE_CREDENTIAL, ROW,
};
use super::policy::PlacementPolicy;
use super::reaper::{Action, Blocked, TickCtx, TickReport};
use super::types::Secs;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// What one attempt answered, as the row records it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttemptAnswer {
    /// Written before the call, with no answer recorded.
    InFlight,
    /// An `exported` receipt that passed the check.
    Exported,
    /// A `refused` receipt.
    Refused,
    /// A `partial` receipt, or an `exported` one that failed the check.
    Partial,
    /// The id was spent and the frame matched: a receipt refusal.
    SpentReceipt,
    /// The id was spent and the frame differed: the general error, an anomaly.
    SpentError,
    /// The call returned nothing, or the reaper died inside it.
    InDoubt,
    /// Nothing was sent to the channel.
    NotCalled,
}

/// How a window ended, from its last attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClosedAs {
    /// An exported answer that passed the check.
    Exported,
    /// A refused answer.
    Refused,
    /// A partial answer, or an exported one that failed the check.
    Partial,
    /// The last attempt was spent, however the window ended.
    Spent,
    /// A call that returned nothing, or a leftover found by W0.
    InDoubt,
    /// Nothing was called.
    NotCalled,
}

/// Why an attempt ended as it did: a code, and words or a structured detail.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct AttemptReason {
    /// The request-level code or the reason name.
    pub(crate) kind: String,
    /// A string, `{ "pids": [..] }` for an escaped writer, or null.
    pub(crate) detail: Option<Value>,
}

impl AttemptReason {
    fn named(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            detail: None,
        }
    }
    fn with(kind: &str, detail: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            detail: Some(Value::String(detail.to_owned())),
        }
    }
}

/// One attempt: one call under one id.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Attempt {
    /// Its number.
    pub(crate) n: u64,
    /// `export:<incarnation>:<n>`.
    pub(crate) operation_id: String,
    /// The window's start.
    pub(crate) window_start: Secs,
    /// When the lane was frozen; null until W1b.
    pub(crate) quiesced_at: Option<Secs>,
    /// When the capture ended; null until W1b.
    pub(crate) captured_at: Option<Secs>,
    /// The reading the chain check used; null until W1b.
    pub(crate) at: Option<Secs>,
    /// The window's deadline.
    pub(crate) deadline: Secs,
    /// The source digest the rescue was built from; null until W1b.
    pub(crate) evidence: Option<String>,
    /// What it answered.
    pub(crate) answer: AttemptAnswer,
    /// Why.
    pub(crate) reason: Option<AttemptReason>,
}

/// The window the reaper last opened.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Window {
    /// The first attempt it holds.
    pub(crate) first_n: u64,
    /// The last one.
    pub(crate) last_n: u64,
    /// How many calls it has made.
    pub(crate) calls: u32,
    /// Its start, `t0` of every call in it.
    pub(crate) start: Secs,
    /// Null while open.
    pub(crate) closed_as: Option<ClosedAs>,
}

/// The refusal counter: the same reason, window after window.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RefusalAsk {
    /// The reason being counted.
    pub(crate) reason: Option<String>,
    /// How many windows in a row.
    pub(crate) count: u32,
    /// One ask has been raised.
    pub(crate) raised: bool,
}

/// The spent counter: windows in a row that closed spent.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct SpentAsk {
    /// How many windows in a row.
    pub(crate) windows: u32,
    /// One ask has been raised.
    pub(crate) raised: bool,
}

/// Both counters. They only ever raise one ask each; the retries never stop.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Asks {
    /// The refusal counter.
    pub(crate) refusal: RefusalAsk,
    /// The spent counter.
    pub(crate) spent: SpentAsk,
}

/// A reference into the channel, never a body. Informational: delete never rests on it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReceiptRef {
    /// The output.
    pub(crate) output_id: String,
    /// Its hash.
    pub(crate) sha256: String,
    /// Where it went.
    pub(crate) destination: Destination,
    /// When it is kept until.
    pub(crate) expires_at: Secs,
    /// The attempt that placed it.
    pub(crate) operation_id: String,
}

/// What the channel does not hold, by code; `output_id` is null for a request-level code.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Remaining {
    /// The output concerned.
    pub(crate) output_id: Option<String>,
    /// Always a code.
    pub(crate) name: String,
    /// Words.
    pub(crate) detail: String,
}

/// The harvest address, pinned when the lane is established.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Journal {
    /// The destination (the cold home's bucket).
    pub(crate) destination: String,
    /// `<policy.journal_prefix><incarnation>/`.
    pub(crate) prefix: String,
    /// The digest of the channel configuration it was derived from.
    pub(crate) config_digest: String,
}

/// Which node revision the store was last harvested at, and which was acknowledged.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Harvest {
    /// The `node_revision` the last W0 or W2 covered.
    pub(crate) covers: Option<u64>,
    /// The last one acknowledged.
    pub(crate) acked: Option<u64>,
    /// The last error, or null.
    pub(crate) error: Option<String>,
}

/// The node-owned export section of the row.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportSection {
    /// The outcome, set only as the answer table says.
    pub(crate) state: ExportState,
    /// Pinned once, when the first window opens.
    pub(crate) expires_at: Option<Secs>,
    /// The identity every call is made under; fixed in the declaration.
    pub(crate) actor: Actor,
    /// The highest attempt number opened.
    pub(crate) n: u64,
    /// The last window.
    pub(crate) window: Option<Window>,
    /// The last D attempts; older ones are the ids `1..=n-D`.
    pub(crate) attempts: Vec<Attempt>,
    /// The ask counters.
    pub(crate) asks: Asks,
    /// Informational; only grows.
    pub(crate) receipts: Vec<ReceiptRef>,
    /// Null until judged.
    pub(crate) rescue: Option<RescueState>,
    /// The receipt's own sentence.
    pub(crate) undeclared: Option<String>,
    /// Not held, by code.
    pub(crate) remaining: Vec<Remaining>,
    /// The harvest address.
    pub(crate) journal: Journal,
    /// The harvest's progress.
    pub(crate) harvest: Harvest,
}

impl ExportSection {
    /// The section before any window.
    pub(crate) fn fresh(actor: Actor, journal: Journal) -> Self {
        Self {
            state: ExportState::None,
            expires_at: None,
            actor,
            n: 0,
            window: None,
            attempts: Vec::new(),
            asks: Asks::default(),
            receipts: Vec::new(),
            rescue: None,
            undeclared: None,
            remaining: Vec::new(),
            journal,
            harvest: Harvest::default(),
        }
    }

    /// The last attempt, if any.
    pub(crate) fn last_attempt(&self) -> Option<&Attempt> {
        self.attempts.last()
    }
}

/// The object the harvest writes: a locked snapshot of the listing, or the node's own error.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct JournalObject {
    /// The `node_revision` it covers.
    pub(crate) node_revision: u64,
    /// The node clock when it was taken.
    pub(crate) taken_at: Secs,
    /// The listing, or why there is none.
    pub(crate) result: JournalResult,
}

/// What the snapshot held.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JournalResult {
    /// The listing.
    Listing(OperationsReport),
    /// `mb` exited non-zero: a store that lost its seed, or one that cannot say.
    Error {
        /// `unknown-assignment` or `other`.
        error: String,
        /// The first line.
        detail: String,
    },
}

/// What the harvest credential may do: create objects under one prefix, until it expires.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HarvestAuth {
    /// When it stops working, in the node clock.
    pub(crate) expires: Secs,
    /// The only destination it may create in.
    pub(crate) destination: String,
    /// The only prefix it may create under.
    pub(crate) prefix: String,
}

/// A put's outcome. "Already exists" counts as an acknowledgement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PutOutcome {
    /// The object was written.
    Created,
    /// An earlier attempt of the same `covers` wrote it.
    AlreadyExists,
}

/// The error text of a harvest step the client gave up on.
pub(crate) const HARVEST_TIMEOUT: &str = "harvest-timeout";

/// Where the harvest goes: a create-only put under the harvest credential. The credential can
/// neither read, list nor delete, and the sink says so when it is asked to.
pub(crate) trait JournalSink {
    /// Create `key` unless it exists, abandoned after `limit` monotonic seconds. A put that is
    /// abandoned may or may not have landed.
    fn put_within(
        &mut self,
        auth: &HarvestAuth,
        key: &str,
        body: &str,
        limit: Secs,
    ) -> Result<PutOutcome, String>;
    /// Read an object under the harvest credential. Always refused.
    fn read_as(&self, auth: &HarvestAuth, key: &str) -> Result<String, String>;
    /// List keys under the harvest credential. Always refused.
    fn list_as(&self, auth: &HarvestAuth, prefix: &str) -> Result<Vec<String>, String>;
    /// Delete an object under the harvest credential. Always refused.
    fn delete_as(&mut self, auth: &HarvestAuth, key: &str) -> Result<(), String>;
}

#[derive(Default)]
struct JournalInner {
    objects: BTreeMap<String, String>,
    puts: u32,
    refused: Vec<String>,
}

/// The off-node journal destination. Clones share one store, so the node's sink and the
/// coordinator's reader see the same objects.
#[derive(Clone)]
pub(crate) struct FakeJournal {
    inner: Rc<RefCell<JournalInner>>,
    clock: ManualClock,
    /// The bucket this destination is.
    destination: String,
    /// The destination cannot be reached.
    pub(crate) unreachable: Rc<RefCell<bool>>,
    /// Clocks that move forward by `takes` on every put, so a harvest can spend its budget.
    clocks: Rc<RefCell<Vec<ManualClock>>>,
    takes: Rc<std::cell::Cell<Secs>>,
    /// Create the object, then fail the put: the acknowledgement is lost.
    pub(crate) fail_after_create: Rc<std::cell::Cell<bool>>,
}

impl FakeJournal {
    /// A destination reading `clock` as its own.
    pub(crate) fn new(clock: ManualClock, destination: &str) -> Self {
        Self {
            inner: Rc::default(),
            clock,
            destination: destination.to_owned(),
            unreachable: Rc::default(),
            clocks: Rc::default(),
            takes: Rc::default(),
            fail_after_create: Rc::default(),
        }
    }

    /// Every put moves these clocks forward by `secs`.
    pub(crate) fn spend_on_put(&self, clocks: Vec<ManualClock>, secs: Secs) {
        *self.clocks.borrow_mut() = clocks;
        self.takes.set(secs);
    }

    /// How long a put takes.
    pub(crate) fn set_takes(&self, secs: Secs) {
        self.takes.set(secs);
    }

    /// Make the destination (un)reachable.
    pub(crate) fn set_unreachable(&self, down: bool) {
        *self.unreachable.borrow_mut() = down;
    }

    /// The bucket this is.
    pub(crate) fn destination(&self) -> &str {
        &self.destination
    }

    /// The coordinator's read: every object under `prefix`, by key.
    pub(crate) fn read_prefix(&self, prefix: &str) -> Vec<(String, String)> {
        self.inner
            .borrow()
            .objects
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(key, body)| (key.clone(), body.clone()))
            .collect()
    }

    /// How many puts were accepted.
    pub(crate) fn puts(&self) -> u32 {
        self.inner.borrow().puts
    }

    /// Keys a put was refused for, with the reason.
    pub(crate) fn refusals(&self) -> Vec<String> {
        self.inner.borrow().refused.clone()
    }
}

impl FakeJournal {
    /// A put with no client limit: for the tests of the sink itself.
    pub(crate) fn put_if_absent(
        &mut self,
        auth: &HarvestAuth,
        key: &str,
        body: &str,
    ) -> Result<PutOutcome, String> {
        self.put_within(auth, key, body, Secs::MAX / 4)
    }

    fn refuse_kind(&self, auth: &HarvestAuth, key: &str, kind: &str) -> String {
        let why = if self.clock.now() >= auth.expires {
            "credential-expired".to_owned()
        } else {
            format!("harvest-credential-cannot-{kind}")
        };
        self.inner
            .borrow_mut()
            .refused
            .push(format!("{key}: {why}"));
        why
    }
}

impl JournalSink for FakeJournal {
    fn read_as(&self, auth: &HarvestAuth, key: &str) -> Result<String, String> {
        Err(self.refuse_kind(auth, key, "read"))
    }

    fn list_as(&self, auth: &HarvestAuth, prefix: &str) -> Result<Vec<String>, String> {
        Err(self.refuse_kind(auth, prefix, "list"))
    }

    fn delete_as(&mut self, auth: &HarvestAuth, key: &str) -> Result<(), String> {
        Err(self.refuse_kind(auth, key, "delete"))
    }

    fn put_within(
        &mut self,
        auth: &HarvestAuth,
        key: &str,
        body: &str,
        limit: Secs,
    ) -> Result<PutOutcome, String> {
        // The put takes its time on the clocks, or until the client's limit, where the client
        // kills it: whatever the destination had done by then stays done.
        let takes = self.takes.get();
        for clock in self.clocks.borrow().iter() {
            clock.advance(takes.min(limit.max(0)));
        }
        let ran_past_limit = takes > limit;
        let mut inner = self.inner.borrow_mut();
        let mut refuse = |why: &str| {
            inner.refused.push(format!("{key}: {why}"));
            Err(why.to_owned())
        };
        if self.clock.now() >= auth.expires {
            return refuse("credential-expired");
        }
        if auth.destination != self.destination || !key.starts_with(&auth.prefix) {
            return refuse("outside-credential-scope");
        }
        if *self.unreachable.borrow() {
            return refuse("destination-unreachable");
        }
        if inner.objects.contains_key(key) {
            if ran_past_limit {
                return Err(HARVEST_TIMEOUT.to_owned());
            }
            return Ok(PutOutcome::AlreadyExists);
        }
        inner.objects.insert(key.to_owned(), body.to_owned());
        inner.puts += 1;
        if ran_past_limit {
            return Err(HARVEST_TIMEOUT.to_owned());
        }
        if self.fail_after_create.get() {
            return Err("timeout".to_owned());
        }
        Ok(PutOutcome::Created)
    }
}

/// A durable write failed: the tick ends at once and runs nothing after it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WriteFailed;

/// One row write: atomic, and it bumps `node_revision` by one.
pub(crate) fn commit(ctx: &mut TickCtx<'_>, row: &mut NodeRow) -> Result<(), WriteFailed> {
    row.sections.observation.node_revision += 1;
    row.sections.observation.node_reported_at = ctx.clock.now();
    save(ctx.store, ROW, row).map_err(|_| WriteFailed)
}

/// Mark that the next commit is one of the two that move `harvest.covers`.
fn covers_next(row: &mut NodeRow) {
    row.sections.export.harvest.covers = Some(row.sections.observation.node_revision + 1);
}

fn attempt_mut(row: &mut NodeRow, n: u64) -> &mut Attempt {
    row.sections
        .export
        .attempts
        .iter_mut()
        .rev()
        .find(|attempt| attempt.n == n)
        .expect("an attempt that was opened is in the row")
}

fn trim_attempts(row: &mut NodeRow, policy: &PlacementPolicy) {
    let keep = policy.export_attempt_detail as usize;
    let attempts = &mut row.sections.export.attempts;
    if attempts.len() > keep {
        attempts.drain(..attempts.len() - keep);
    }
}

/// The operation id of attempt `n`.
pub(crate) fn operation_id(incarnation: &str, n: u64) -> String {
    format!("export:{incarnation}:{n}")
}

/// The listing prefix of this incarnation's attempts: the closing colon matches no other.
pub(crate) fn op_prefix(incarnation: &str) -> String {
    format!("export:{incarnation}:")
}

fn closed_as_of(answer: AttemptAnswer) -> ClosedAs {
    match answer {
        AttemptAnswer::Exported => ClosedAs::Exported,
        AttemptAnswer::Refused => ClosedAs::Refused,
        AttemptAnswer::Partial => ClosedAs::Partial,
        AttemptAnswer::SpentReceipt | AttemptAnswer::SpentError => ClosedAs::Spent,
        AttemptAnswer::InDoubt | AttemptAnswer::InFlight => ClosedAs::InDoubt,
        AttemptAnswer::NotCalled => ClosedAs::NotCalled,
    }
}

/// The reason the refusal counter takes from a window's last attempt, or `None` to reset it.
fn counted_reason(closed: ClosedAs, last: &Attempt) -> Option<String> {
    let kind = last.reason.as_ref().map(|reason| reason.kind.as_str());
    match closed {
        ClosedAs::Spent | ClosedAs::Exported => None,
        ClosedAs::Refused | ClosedAs::Partial => kind.map(str::to_owned),
        ClosedAs::InDoubt => (kind == Some("channel-error")).then(|| "channel-error".to_owned()),
        ClosedAs::NotCalled => match kind {
            Some("clock-bound" | "clock-step") => Some("clock".to_owned()),
            Some("stub-write") => Some("stub".to_owned()),
            _ => None,
        },
    }
}

/// Close the window and update both ask counters, once per window. Raising an ask is a report
/// action and a flag in the row; the retries never stop.
pub(crate) fn close_window(
    row: &mut NodeRow,
    closed: ClosedAs,
    policy: &PlacementPolicy,
    report: &mut TickReport,
) {
    let export = &mut row.sections.export;
    let reason = export
        .last_attempt()
        .and_then(|last| counted_reason(closed, last));
    if let Some(window) = export.window.as_mut() {
        window.closed_as = Some(closed);
    }
    // The spent counter adds a window only when the window closed spent; anything else resets it.
    if closed == ClosedAs::Spent {
        export.asks.spent.windows += 1;
        if export.asks.spent.windows >= policy.spent_ask_after && !export.asks.spent.raised {
            export.asks.spent.raised = true;
            report.actions.push(Action::Ask("spent".to_owned()));
        }
    } else {
        export.asks.spent = SpentAsk::default();
    }
    match reason {
        None => export.asks.refusal = RefusalAsk::default(),
        Some(reason) => {
            let refusal = &mut export.asks.refusal;
            if refusal.reason.as_deref() == Some(reason.as_str()) {
                refusal.count += 1;
            } else {
                *refusal = RefusalAsk {
                    reason: Some(reason.clone()),
                    count: 1,
                    raised: false,
                };
            }
            if refusal.count >= policy.refusal_ask_after && !refusal.raised {
                refusal.raised = true;
                report
                    .actions
                    .push(Action::Ask(format!("refusal:{reason}")));
            }
        }
    }
    report.actions.push(Action::WindowClosed(closed));
}

/// W0: step (1) of a tick. A leftover `in_flight` attempt or an open window means the previous
/// holder of the lock is gone: kill its call scope, turn only the `in_flight` attempt into
/// `in_doubt`, close an open window as its last attempt's kind, and move `covers`.
pub(crate) fn w0(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    report: &mut TickReport,
) -> Result<(), WriteFailed> {
    let export = &row.sections.export;
    let leftover = export
        .attempts
        .iter()
        .any(|attempt| attempt.answer == AttemptAnswer::InFlight);
    let open = export
        .window
        .as_ref()
        .is_some_and(|window| window.closed_as.is_none());
    if !leftover && !open {
        return Ok(());
    }
    ctx.host.kill_call_scope();
    for attempt in &mut row.sections.export.attempts {
        if attempt.answer == AttemptAnswer::InFlight {
            attempt.answer = AttemptAnswer::InDoubt;
            attempt.reason = Some(AttemptReason::named("reaper-died"));
        }
    }
    if open {
        let closed = row
            .sections
            .export
            .last_attempt()
            .map_or(ClosedAs::InDoubt, |last| closed_as_of(last.answer));
        close_window(row, closed, ctx.policy, report);
    }
    covers_next(row);
    commit(ctx, row)
}

/// Whether a window is due now: none has opened; or before the horizon, on every fire; or at
/// and after it, once `stranded_retry` has passed since the last window began.
pub(crate) fn window_due(
    row: &NodeRow,
    now: Secs,
    lease: &Lease,
    policy: &PlacementPolicy,
) -> bool {
    match row.sections.export.window.as_ref() {
        None => true,
        Some(window) => now < lease.horizon() || now - window.start >= policy.stranded_retry,
    }
}

/// Step (6)'s label: at the first tick at or after the horizon, a begun, unswept, unrefused
/// incarnation that has not exported is `stranded`, from `none` too.
pub(crate) fn mark_stranded(row: &mut NodeRow, now: Secs, lease: &Lease, report: &mut TickReport) {
    let export = &mut row.sections.export;
    if row.begun_at.is_some()
        && !row.swept
        && !row.refused
        && now >= lease.horizon()
        && export.state != ExportState::Exported
        && export.state != ExportState::Stranded
    {
        export.state = ExportState::Stranded;
        report.actions.push(Action::Stranded);
    }
}

/// The result of the receipt check on one non-spent receipt.
#[derive(Debug, Default)]
pub(crate) struct Verdict {
    /// Outputs that passed: hash matches the manifest and the destination is off the node.
    pub(crate) passed: Vec<ReceiptRef>,
    /// The receipt's own refused entries plus the check's failures, never two for one output.
    pub(crate) remaining: Vec<Remaining>,
    /// The bundle itself passed.
    pub(crate) bundle_passed: bool,
}

/// The receipt check looks at the current answer alone: every declared output, except a bundle an
/// `empty_rescue` settles, must appear in `exported` with the manifest's hash and an off-node
/// destination. A destination is read by its store tag, never by the receipt's sentence.
pub(crate) fn check_receipt(
    receipt: &ExportReceipt,
    declaration: &Declaration,
    manifest: &BTreeMap<String, Option<FileFacts>>,
) -> Verdict {
    let mut verdict = Verdict::default();
    for refused in &receipt.refused {
        verdict.remaining.push(Remaining {
            output_id: refused.output_id.clone(),
            name: refused.name.clone(),
            detail: refused.detail.clone(),
        });
    }
    for output in &declaration.outputs {
        let settled = output.kind == OutputKind::RescueBundle && receipt.empty_rescue.is_some();
        if settled {
            continue;
        }
        let id = Some(output.output_id.clone());
        if receipt.refused.iter().any(|entry| entry.output_id == id) {
            continue; // the receipt's own entry wins
        }
        let failure = |name: &str, detail: String| Remaining {
            output_id: id.clone(),
            name: name.to_owned(),
            detail,
        };
        match receipt
            .exported
            .iter()
            .find(|entry| entry.output_id == output.output_id)
        {
            None => verdict
                .remaining
                .push(failure("receipt-missing", "in neither list".to_owned())),
            Some(entry) if !entry.destination.off_node() => verdict
                .remaining
                .push(failure("destination-on-node", entry.destination.label())),
            Some(entry) => {
                let expected = manifest
                    .get(&output.output_id)
                    .and_then(|facts| facts.as_ref())
                    .map(|facts| facts.sha256.as_str());
                if expected != Some(entry.sha256.as_str()) {
                    verdict.remaining.push(failure(
                        "receipt-mismatch",
                        format!("receipt {} manifest {expected:?}", entry.sha256),
                    ));
                } else {
                    if output.kind == OutputKind::RescueBundle {
                        verdict.bundle_passed = true;
                    }
                    verdict.passed.push(ReceiptRef {
                        output_id: entry.output_id.clone(),
                        sha256: entry.sha256.clone(),
                        destination: entry.destination.clone(),
                        expires_at: entry.expires_at,
                        operation_id: receipt.operation_id.clone(),
                    });
                }
            }
        }
    }
    verdict
}

fn is_spent_receipt(receipt: &ExportReceipt) -> bool {
    receipt.status == ReceiptStatus::Refused
        && receipt.refused.len() == 1
        && receipt.refused[0].name == SPENT_NAME
        && receipt.refused[0].output_id.is_none()
}

/// Close the attempt that never reached the channel: W2 with the reason, the window closed in the
/// same write.
fn close_not_called(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    n: u64,
    reason: AttemptReason,
    report: &mut TickReport,
) -> Result<(), WriteFailed> {
    let attempt = attempt_mut(row, n);
    attempt.answer = AttemptAnswer::NotCalled;
    attempt.reason = Some(reason);
    close_window(row, ClosedAs::NotCalled, ctx.policy, report);
    covers_next(row);
    report
        .actions
        .push(Action::ExportAttempt(row.sections.export.state));
    commit(ctx, row)
}

/// What a staged bundle is remembered by: the evidence it was built from and its own hash.
fn staged_key(evidence: &str, sha256: &str) -> String {
    format!("{evidence}:{sha256}")
}

/// The hash of the file now at the rescue path, when there is one.
fn bundle_sha(ctx: &TickCtx<'_>, declaration: &Declaration) -> Option<String> {
    let bundle = declaration.bundle();
    ctx.host
        .read_outputs(&declaration.incarnation_root, &declaration.outputs)
        .into_iter()
        .find(|(id, _)| *id == bundle.output_id)
        .and_then(|(_, facts)| facts)
        .map(|facts| facts.sha256)
}

/// The node credential the channel runs the reaper's calls under: from its own file, scoped to
/// the incarnation of the declaration. A credential that cannot be read is an expired one.
fn node_auth(ctx: &TickCtx<'_>, declaration: &Declaration) -> Auth {
    match load::<Credential>(ctx.store, NODE_CREDENTIAL) {
        Some(credential) => auth_from(&credential),
        None => Auth {
            expires: i64::MIN,
            incarnation: declaration.incarnation.clone(),
            assignment_id: declaration.assignment_id.clone(),
            slot_root: declaration.incarnation_root.clone(),
            object_prefix: String::new(),
        },
    }
}

/// The identity a node credential file stands for.
pub(crate) fn auth_from(credential: &Credential) -> Auth {
    Auth {
        expires: credential.expires,
        incarnation: credential.incarnation.clone(),
        assignment_id: credential.assignment_id.clone(),
        slot_root: credential.slot_root.clone(),
        object_prefix: credential.object_prefix.clone(),
    }
}

/// The chain every call is made on: `window_start <= quiesced_at <= captured_at <= at <=
/// deadline`, and enough of the window left to make a call at all.
pub(crate) fn chain_ok(
    window_start: Secs,
    quiesced_at: Secs,
    captured_at: Secs,
    at: Secs,
    deadline: Secs,
    policy: &PlacementPolicy,
) -> Result<(), &'static str> {
    if !(window_start <= quiesced_at && quiesced_at <= captured_at && captured_at <= at) {
        return Err("clock-step");
    }
    if at > deadline || deadline - at < policy.min_export_window {
        return Err("window-spent");
    }
    Ok(())
}

/// Open a window and run it: one first attempt and, after a spent answer, its continuations.
pub(crate) fn run_window(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    declaration: &Declaration,
    lease: &Lease,
    roots: &[String],
    report: &mut TickReport,
) -> Result<(), WriteFailed> {
    let policy = ctx.policy;
    let t0 = ctx.clock.now();
    let n = row.sections.export.n + 1;
    let deadline = t0 + policy.quiesce + policy.export;
    if row.sections.export.expires_at.is_none() {
        row.sections.export.expires_at =
            Some(row.teardown_start.unwrap_or(t0) + policy.salvage_retention);
    }
    let mono_open = ctx.mono.now();
    // W1: the window and its first attempt, before anything else.
    row.sections.export.n = n;
    row.sections.export.window = Some(Window {
        first_n: n,
        last_n: n,
        calls: 0,
        start: t0,
        closed_as: None,
    });
    row.sections.export.attempts.push(Attempt {
        n,
        operation_id: operation_id(&declaration.incarnation, n),
        window_start: t0,
        quiesced_at: None,
        captured_at: None,
        at: None,
        deadline,
        evidence: None,
        answer: AttemptAnswer::InFlight,
        reason: None,
    });
    trim_attempts(row, policy);
    if n == 1 {
        row.sections.teardown_phase = super::census::TeardownPhase::Quiescing;
    }
    commit(ctx, row)?;
    report.actions.push(Action::AttemptOpened(n));

    // The window's own budget on the monotonic clock: a backward step of the wall clock cannot
    // stretch it.
    let over = |ctx: &TickCtx<'_>, limit: Secs| ctx.mono.now() - mono_open > limit;

    // (2) Quiesce, again: every window freezes the lane and verifies its holders.
    let freeze_left = policy.quiesce - (ctx.mono.now() - mono_open);
    if let Err(error) = ctx.host.freeze_lane_within(freeze_left) {
        if is_abandoned(&error) {
            // Abandoned at its limit: the child was killed, nothing was sent.
            return close_not_called(ctx, row, n, AttemptReason::named("step-timeout"), report);
        }
        report.blocked = Some(Blocked::Unverified(vec![error.clone()]));
        return close_not_called(
            ctx,
            row,
            n,
            AttemptReason::with("freeze-failed", &error),
            report,
        );
    }
    let lane = ctx.host.lane_pids();
    let escaped: BTreeSet<u32> = roots
        .iter()
        .flat_map(|root| ctx.host.holders(root))
        .filter(|pid| !lane.contains(pid))
        .collect();
    if !escaped.is_empty() {
        let pids: Vec<u32> = escaped.into_iter().collect();
        row.last_outcome = Some("escaped_writer".to_owned());
        report.blocked = Some(Blocked::Escaped(pids.clone()));
        let reason = AttemptReason {
            kind: "escaped-writer".to_owned(),
            detail: Some(json!({ "pids": pids })),
        };
        return close_not_called(ctx, row, n, reason, report);
    }
    if over(ctx, policy.quiesce) {
        return close_not_called(ctx, row, n, AttemptReason::named("step-timeout"), report);
    }
    let quiesced_at = ctx.clock.now();
    if n == 1 {
        report.actions.push(Action::Quiesced);
    }

    // (3) Capture, all after the quiesce.
    let handoff = declaration.output_abs(&declaration.handoff);
    if !ctx.host.file_exists(&handoff) {
        let why = if row.teardown_start == Some(lease.effective) {
            "expiry"
        } else {
            "stop"
        };
        if ctx
            .host
            .write_text(&handoff, &format!("teardown: {why}"))
            .is_err()
        {
            return close_not_called(ctx, row, n, AttemptReason::named("stub-write"), report);
        }
    }
    let checkout = declaration.checkout();
    let commit_id = ctx.host.lane_commit(&checkout);
    let bundle = declaration.bundle().clone();
    let evidence = ctx.host.evidence(
        &checkout,
        &declaration.incarnation_root,
        &declaration.outputs,
        &bundle.path,
    );
    let git = ctx.host.git_facts(&checkout);
    let bundle_abs = declaration.output_abs(&bundle.output_id);
    let mut empty: Option<EmptyRescue> = None;
    match &git {
        Some(facts) if facts.clean() => {
            // A clean lane presents no bundle: whatever stands at the rescue path is not ours,
            // and the door prefers a bundle that arrives over the record.
            row.staged_rescue = None;
            if ctx.host.remove_file(&bundle_abs).is_err() {
                return close_not_called(
                    ctx,
                    row,
                    n,
                    AttemptReason::named("rescue-clear-failed"),
                    report,
                );
            }
            empty = Some(EmptyRescue {
                head: facts.head.clone(),
                upstream: facts.upstream.clone(),
                ahead: facts.ahead,
                behind: facts.behind,
                porcelain_status: facts.porcelain.clone(),
                unpushed_refs: facts.unpushed_refs.clone(),
                stash_entries: facts.stash_entries,
                quiesced_at,
                captured_at: quiesced_at,
            });
        }
        Some(_) => {
            // A staged bundle is presented again only if it is the file we built from this very
            // evidence: its hash must still be the one we recorded when we built it, so a file the
            // lane planted or a stale one never passes for it.
            let sha_now = bundle_sha(ctx, declaration);
            let reusable = ctx.host.file_exists(&bundle_abs)
                && sha_now.as_ref().is_some_and(|sha| {
                    row.staged_rescue.as_deref() == Some(staged_key(&evidence, sha).as_str())
                });
            if !reusable {
                row.staged_rescue = None;
                // Whatever stands there now is not trusted: clear it, then build. A failed build
                // is cleared again below, and the door says `rescue-missing`.
                if ctx.host.remove_file(&bundle_abs).is_err() {
                    return close_not_called(
                        ctx,
                        row,
                        n,
                        AttemptReason::named("rescue-clear-failed"),
                        report,
                    );
                }
                let capture_left = policy.quiesce + policy.export
                    - policy.min_export_window
                    - (ctx.mono.now() - mono_open);
                match ctx
                    .host
                    .build_bundle_within(&checkout, &bundle_abs, &evidence, capture_left)
                {
                    Ok(()) => {
                        if let Some(sha) = bundle_sha(ctx, declaration) {
                            row.staged_rescue = Some(staged_key(&evidence, &sha));
                        }
                    }
                    Err(error) if is_abandoned(&error) => {
                        // The half-built file is not trusted: the next window clears it.
                        return close_not_called(
                            ctx,
                            row,
                            n,
                            AttemptReason::named("step-timeout"),
                            report,
                        );
                    }
                    Err(_) => {
                        // A build that failed may have left a half-written file, and nothing in
                        // the host's contract says it did not. Whatever stands there is cleared
                        // before the door can hash it, and a file that cannot be cleared is a
                        // window that does not call. With none left, the door says
                        // `rescue-missing`.
                        if ctx.host.remove_file(&bundle_abs).is_err() {
                            return close_not_called(
                                ctx,
                                row,
                                n,
                                AttemptReason::named("rescue-clear-failed"),
                                report,
                            );
                        }
                    }
                }
            }
        }
        None => {
            // The checkout cannot be read (it is gone, or not a repository): there is nothing
            // to prove empty and nothing honest to bundle. Whatever stands at the rescue path
            // is not ours, so it is cleared, and the door says `rescue-missing`; the lane stays.
            row.staged_rescue = None;
            if ctx.host.remove_file(&bundle_abs).is_err() {
                return close_not_called(
                    ctx,
                    row,
                    n,
                    AttemptReason::named("rescue-clear-failed"),
                    report,
                );
            }
        }
    }
    let read_left =
        policy.quiesce + policy.export - policy.min_export_window - (ctx.mono.now() - mono_open);
    let manifest: BTreeMap<String, Option<FileFacts>> = match ctx.host.read_outputs_within(
        &declaration.incarnation_root,
        &declaration.outputs,
        read_left,
    ) {
        Ok(read) => read.into_iter().collect(),
        Err(_) => {
            return close_not_called(ctx, row, n, AttemptReason::named("step-timeout"), report);
        }
    };
    let captured_at = ctx.clock.now();
    if let Some(proof) = empty.as_mut() {
        proof.captured_at = captured_at;
    }
    if over(
        ctx,
        policy.quiesce + policy.export - policy.min_export_window,
    ) {
        return close_not_called(ctx, row, n, AttemptReason::named("step-timeout"), report);
    }

    // (4) Check, on one reading of the node clock.
    let mut at = ctx.clock.now();
    if let Err(kind) = chain_ok(t0, quiesced_at, captured_at, at, deadline, policy) {
        return close_not_called(ctx, row, n, AttemptReason::named(kind), report);
    }
    // (5) W1b, before the call.
    {
        let attempt = attempt_mut(row, n);
        attempt.quiesced_at = Some(quiesced_at);
        attempt.captured_at = Some(captured_at);
        attempt.at = Some(at);
        attempt.evidence = Some(evidence.clone());
    }
    if let Some(window) = row.sections.export.window.as_mut() {
        window.calls = 1;
    }
    row.sections.teardown_phase = super::census::TeardownPhase::Exporting;
    commit(ctx, row)?;

    let mut current = n;
    loop {
        // (6) The call, under a client timeout of `deadline - now`.
        let request = ExportRequest {
            op: operation_id(&declaration.incarnation, current),
            slot_root: declaration.incarnation_root.clone(),
            commit: commit_id.clone(),
            owner_record: declaration.owner_record.clone(),
            expires_at: row
                .sections
                .export
                .expires_at
                .expect("pinned when the window opened"),
            rescue: RescueRequirement::Required,
            empty_rescue: empty.clone(),
            t0,
            quiesce_seconds: policy.quiesce,
            export_seconds: policy.export,
            at,
            actor: declaration.actor.clone(),
            expected_claim_generation: None,
        };
        let auth = node_auth(ctx, declaration);
        // The client's limit is what is left of the window on the monotonic clock: a wall clock
        // that steps cannot lengthen it.
        let limit = policy.quiesce + policy.export - (ctx.mono.now() - mono_open);
        let outcome = ctx
            .channel
            .export_within(&auth, &declaration.assignment_id, &request, limit);
        let timed_out = matches!(outcome, Err(ChannelError::Abandoned));
        if timed_out {
            // The client gave up: nothing it started may keep writing the store.
            ctx.host.kill_call_scope();
        }
        // (7) W2: record what came back.
        let spent = record_answer(
            ctx,
            row,
            declaration,
            &manifest,
            current,
            Some(outcome),
            report,
        )?;
        let window = row
            .sections
            .export
            .window
            .clone()
            .expect("the window is open");
        let may_continue =
            spent && window.calls < policy.export_calls_per_window && window.closed_as.is_none();
        if !may_continue {
            return Ok(());
        }
        // A continuation: a fresh reading and the same chain, before its own W1b.
        at = ctx.clock.now();
        // The monotonic clock must leave room too: a wall clock that stepped back during the
        // call can make the wall chain look fine when the window is spent.
        let mono_left = policy.quiesce + policy.export - (ctx.mono.now() - mono_open);
        let chain = chain_ok(t0, quiesced_at, captured_at, at, deadline, policy);
        if chain.is_err() || mono_left < policy.min_export_window {
            // W2w: no attempt exists; the window closes spent.
            close_window(row, ClosedAs::Spent, policy, report);
            commit(ctx, row)?;
            return Ok(());
        }
        current = row.sections.export.n + 1;
        row.sections.export.n = current;
        if let Some(window) = row.sections.export.window.as_mut() {
            window.last_n = current;
            window.calls += 1;
        }
        row.sections.export.attempts.push(Attempt {
            n: current,
            operation_id: operation_id(&declaration.incarnation, current),
            window_start: t0,
            quiesced_at: Some(quiesced_at),
            captured_at: Some(captured_at),
            at: Some(at),
            deadline,
            evidence: Some(evidence.clone()),
            answer: AttemptAnswer::InFlight,
            reason: None,
        });
        trim_attempts(row, policy);
        commit(ctx, row)?;
        report.actions.push(Action::AttemptOpened(current));
    }
}

/// W2 for one attempt. Returns whether the answer was a spent one, which allows a continuation
/// while calls remain; the write that ends a window closes it in the same commit.
fn record_answer(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    declaration: &Declaration,
    manifest: &BTreeMap<String, Option<FileFacts>>,
    n: u64,
    outcome: Option<Result<ExportReceipt, ChannelError>>,
    report: &mut TickReport,
) -> Result<bool, WriteFailed> {
    let policy = ctx.policy;
    let mut closed: Option<ClosedAs> = None;
    let mut spent = false;
    match outcome {
        // The client gave up: the call may have framed the operation and landed objects, and the
        // reaper cannot know. The id is spent either way and never called again.
        None | Some(Err(ChannelError::Abandoned)) => {
            let attempt = attempt_mut(row, n);
            attempt.answer = AttemptAnswer::InDoubt;
            attempt.reason = Some(AttemptReason::named("client-timeout"));
            closed = Some(ClosedAs::InDoubt);
        }
        Some(Err(ChannelError::AtOutsideClockBound)) => {
            let attempt = attempt_mut(row, n);
            attempt.answer = AttemptAnswer::NotCalled;
            attempt.reason = Some(AttemptReason::named("clock-bound"));
            closed = Some(ClosedAs::NotCalled);
        }
        Some(Err(ChannelError::SpentOperation(text))) => {
            let attempt = attempt_mut(row, n);
            attempt.answer = AttemptAnswer::SpentError;
            attempt.reason = Some(AttemptReason::with("spent-error", &text));
            spent = true;
        }
        Some(Err(ChannelError::UnknownAssignment(text))) | Some(Err(ChannelError::Other(text))) => {
            let first = text.lines().next().unwrap_or("").to_owned();
            let attempt = attempt_mut(row, n);
            attempt.answer = AttemptAnswer::InDoubt;
            attempt.reason = Some(AttemptReason::with("channel-error", &first));
            closed = Some(ClosedAs::InDoubt);
        }
        Some(Ok(receipt)) if is_spent_receipt(&receipt) => {
            let attempt = attempt_mut(row, n);
            attempt.answer = AttemptAnswer::SpentReceipt;
            attempt.reason = Some(AttemptReason::named(SPENT_NAME));
            spent = true;
        }
        Some(Ok(receipt)) => {
            let verdict = check_receipt(&receipt, declaration, manifest);
            let request_level = receipt
                .refused
                .iter()
                .find(|entry| entry.output_id.is_none());
            let reason = request_level.map(|entry| AttemptReason::with(&entry.name, &entry.detail));
            let failed = !verdict.remaining.is_empty();
            let rescue_missing = verdict
                .remaining
                .iter()
                .any(|entry| entry.name == "rescue-missing");
            let (answer, state) = match (receipt.status, failed) {
                (ReceiptStatus::Exported, false) => {
                    (AttemptAnswer::Exported, ExportState::Exported)
                }
                (ReceiptStatus::Exported, true) | (ReceiptStatus::Partial, _) => {
                    (AttemptAnswer::Partial, ExportState::Partial)
                }
                (ReceiptStatus::Refused, _) => (AttemptAnswer::Refused, ExportState::Refused),
            };
            let attempt = attempt_mut(row, n);
            attempt.answer = answer;
            attempt.reason = reason;
            closed = Some(closed_as_of(answer));
            let export = &mut row.sections.export;
            for passed in verdict.passed {
                if !export.receipts.contains(&passed) {
                    export.receipts.push(passed);
                }
            }
            // Once stranded, refused and partial answers leave the label alone.
            if !(export.state == ExportState::Stranded && state != ExportState::Exported) {
                export.state = state;
            }
            match state {
                ExportState::Exported => {
                    export.remaining.clear();
                    export.rescue = Some(if receipt.empty_rescue.is_some() {
                        RescueState::Empty
                    } else {
                        RescueState::Present
                    });
                    export.undeclared = Some(receipt.undeclared.clone());
                    row.sections.teardown_phase = super::census::TeardownPhase::Deleting;
                }
                ExportState::Partial => {
                    // Both partial rows of the answer table (an exported answer with a failed
                    // check, and a partial one) set the rescue the same way: present only if
                    // the bundle itself passed, empty if the receipt carries the proof of an
                    // empty rescue, and otherwise unchanged. `missing` is the refused row's.
                    if verdict.bundle_passed {
                        export.rescue = Some(RescueState::Present);
                    } else if receipt.empty_rescue.is_some() {
                        export.rescue = Some(RescueState::Empty);
                    }
                    export.remaining = verdict.remaining.into_iter().collect();
                    export.undeclared = Some(receipt.undeclared.clone());
                }
                _ => {
                    if rescue_missing {
                        export.rescue = Some(RescueState::Missing);
                    }
                    export.remaining = verdict.remaining.into_iter().collect();
                }
            }
        }
    }
    // A window ends in the W2 that ends it; a spent answer that may continue leaves it open.
    let calls = row
        .sections
        .export
        .window
        .as_ref()
        .map_or(0, |window| window.calls);
    if spent && calls >= policy.export_calls_per_window {
        closed = Some(ClosedAs::Spent);
    }
    if let Some(closed) = closed {
        close_window(row, closed, policy, report);
    }
    covers_next(row);
    report
        .actions
        .push(Action::ExportAttempt(row.sections.export.state));
    commit(ctx, row)?;
    Ok(spent)
}

/// The harvest: after a tick's window, and after delete and verify when it ran them, the node
/// writes a locked snapshot of the listing under the pinned journal prefix with the create-only
/// harvest credential. A failed or timed-out harvest is retried on every fire.
pub(crate) fn harvest(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    declaration: &Declaration,
    report: &mut TickReport,
) -> Result<(), WriteFailed> {
    let export = &row.sections.export;
    let Some(covers) = export.harvest.covers else {
        return Ok(());
    };
    if export.harvest.acked.is_some_and(|acked| acked >= covers) {
        return Ok(());
    }
    let policy = ctx.policy;
    let started = ctx.mono.now();
    let taken_at = ctx.clock.now();
    // Listing is a read the node credential makes (the harvest credential only creates), so a
    // missing or expired one fails the listing, not the put.
    let node_auth = node_auth(ctx, declaration);
    let listing = ctx.channel.export_operations_within(
        &node_auth,
        &declaration.assignment_id,
        &op_prefix(&declaration.incarnation),
        policy.harvest - (ctx.mono.now() - started),
    );
    if matches!(listing, Err(ChannelError::Abandoned)) {
        // The listing ate the budget: no copy is written, and the next fire tries again.
        row.sections.export.harvest.error = Some(HARVEST_TIMEOUT.to_owned());
        report
            .actions
            .push(Action::HarvestFailed(HARVEST_TIMEOUT.to_owned()));
        return commit(ctx, row);
    }
    let result = match listing {
        Ok(listing) => JournalResult::Listing(listing),
        Err(ChannelError::UnknownAssignment(text))
            if is_unknown_assignment(&text, &declaration.assignment_id) =>
        {
            JournalResult::Error {
                error: "unknown-assignment".to_owned(),
                detail: text.lines().next().unwrap_or("").to_owned(),
            }
        }
        Err(ChannelError::UnknownAssignment(text))
        | Err(ChannelError::Other(text))
        | Err(ChannelError::SpentOperation(text)) => JournalResult::Error {
            error: "other".to_owned(),
            detail: text.lines().next().unwrap_or("").to_owned(),
        },
        Err(ChannelError::AtOutsideClockBound) => JournalResult::Error {
            error: "other".to_owned(),
            detail: "at-outside-clock-bound".to_owned(),
        },
        // Returned above, before any copy is built; kept total so no arm can panic.
        Err(ChannelError::Abandoned) => JournalResult::Error {
            error: "other".to_owned(),
            detail: "abandoned".to_owned(),
        },
    };
    let object = JournalObject {
        node_revision: covers,
        taken_at,
        result,
    };
    let body = serde_json::to_string(&object).expect("a journal object serializes");
    let auth = load::<HarvestCredential>(ctx.store, HARVEST_CREDENTIAL).map_or(
        HarvestAuth {
            expires: i64::MIN,
            destination: row.sections.export.journal.destination.clone(),
            prefix: row.sections.export.journal.prefix.clone(),
        },
        |credential| HarvestAuth {
            expires: credential.expires,
            destination: credential.destination,
            prefix: credential.prefix,
        },
    );
    let key = format!("{}{covers}.json", row.sections.export.journal.prefix);
    // The budget covers the listing too: a listing that ate it leaves no time to put, and no put
    // is made. A put that itself ran over is not an acknowledgement either.
    let left = policy.harvest - (ctx.mono.now() - started);
    let outcome = if left <= 0 {
        Err(HARVEST_TIMEOUT.to_owned())
    } else {
        ctx.journal.put_within(&auth, &key, &body, left)
    };
    match outcome {
        Ok(_) => {
            row.sections.export.harvest.acked = Some(covers);
            row.sections.export.harvest.error = None;
            report.actions.push(Action::HarvestAcked(covers));
        }
        Err(error) => {
            row.sections.export.harvest.error = Some(error.clone());
            report.actions.push(Action::HarvestFailed(error));
        }
    }
    commit(ctx, row)
}
