//! The node-side reaper: a state machine over the node's own files (design section 5).
//!
//! One `tick` reads the contract, applies the inbox, and does at most the work the lease and the
//! requests make due: warn, sweep a never-delivered slot, or run teardown (quiesce, export,
//! delete, verify). It is the only teardown executor. It never deletes the contract or the node
//! row, never disarms, and returns the `next_fire` it wants.

use super::census::{AllocState, Category, DiskState, ExportState, Measured, TeardownPhase};
use super::channel::OutputsChannel;
use super::clock::Clock;
use super::export::{self, ClosedAs, JournalSink, WriteFailed};
use super::host::{is_abandoned, NodeHost};
use super::lease::Lease;
use super::nodefiles::{
    digest, load, save, Credential, Declaration, InboxRequest, Manifest, NodeRow, PendingLink,
    DECLARATION, INBOX, LEASE, MANIFEST, NODE_CREDENTIAL, REJECTED, ROW,
};
use super::policy::PlacementPolicy;
use super::store::{Found, NodeStore};
use super::types::{Reason, Secs};
use serde::{Deserialize, Serialize};

/// What the caller of a tick provides: the node's own facilities. The policy is not among them.
/// The reaper runs on the one pinned in the contract, so a policy changed on the coordinator's
/// side after establish never moves a margin the lane was promised.
pub(crate) struct TickEnv<'a> {
    /// The node's contract files.
    pub(crate) store: &'a mut dyn NodeStore,
    /// The node's processes and lane roots.
    pub(crate) host: &'a mut dyn NodeHost,
    /// The outputs channel, reached with the node credential.
    pub(crate) channel: &'a mut dyn OutputsChannel,
    /// The off-node journal destination, reached with the create-only harvest credential.
    pub(crate) journal: &'a mut dyn JournalSink,
    /// The node clock, read at the start of the tick.
    pub(crate) now: Secs,
    /// The node clock itself, read again whenever work has taken time.
    pub(crate) clock: &'a dyn Clock,
    /// A monotonic clock.
    pub(crate) mono: &'a dyn Clock,
    /// The incarnation this reaper serves (`--incarnation ID`).
    pub(crate) incarnation: &'a str,
    /// The period of the node's timer, from its unit. A fire that cannot read the contract (the
    /// lock is busy, the files are unreadable) has no pinned policy, and this is all it knows of
    /// when to come back.
    pub(crate) timer_period: Secs,
}

impl<'a> TickEnv<'a> {
    /// The tick's working context over the policy pinned in the contract.
    fn with_policy<'b>(&'b mut self, policy: &'b PlacementPolicy) -> TickCtx<'b> {
        TickCtx {
            store: &mut *self.store,
            host: &mut *self.host,
            channel: &mut *self.channel,
            journal: &mut *self.journal,
            now: self.now,
            clock: self.clock,
            mono: self.mono,
            incarnation: self.incarnation,
            policy,
        }
    }
}

/// Everything one tick needs, once the contract is read.
pub(crate) struct TickCtx<'a> {
    /// The node's contract files.
    pub(crate) store: &'a mut dyn NodeStore,
    /// The node's processes and lane roots.
    pub(crate) host: &'a mut dyn NodeHost,
    /// The outputs channel, reached with the node credential.
    pub(crate) channel: &'a mut dyn OutputsChannel,
    /// The off-node journal destination, reached with the create-only harvest credential.
    pub(crate) journal: &'a mut dyn JournalSink,
    /// The node clock, read at the start of the tick.
    pub(crate) now: Secs,
    /// The node clock itself, read again whenever work has taken time.
    pub(crate) clock: &'a dyn Clock,
    /// A monotonic clock: a backward step of the wall clock cannot stretch a window's lock hold.
    pub(crate) mono: &'a dyn Clock,
    /// The incarnation this reaper serves (`--incarnation ID`); a contract for another one is
    /// never acted on.
    pub(crate) incarnation: &'a str,
    /// The policy pinned in the contract's declaration at establish.
    pub(crate) policy: &'a PlacementPolicy,
}

/// What a tick did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    /// An inbox request was applied.
    Applied(String),
    /// An inbox request was rejected, with the reason.
    Rejected(String, String),
    /// The lane was warned.
    Warned,
    /// A never-delivered slot was swept.
    Swept,
    /// A refusal was executed.
    Refused,
    /// The lane was frozen and its holders verified.
    Quiesced,
    /// An export attempt was recorded, with the export state after it.
    ExportAttempt(ExportState),
    /// A window opened with its first attempt, numbered.
    AttemptOpened(u64),
    /// A window closed as this.
    WindowClosed(ClosedAs),
    /// An ask was raised: `spent`, or `refusal:<reason>`.
    Ask(String),
    /// The journal copy covering this node revision was acknowledged.
    HarvestAcked(u64),
    /// A harvest failed or timed out; it is retried on every fire.
    HarvestFailed(String),
    /// The incarnation is stranded: still not exported at the horizon.
    Stranded,
    /// The lane roots were deleted.
    Deleted,
    /// Zero bytes were proven.
    Verified,
    /// The node rebooted since the last fire.
    Rebooted,
    /// Another run holds the incarnation lock, so this fire did nothing.
    LockBusy,
}

/// Why a tick could not finish its phase.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Blocked {
    /// Writers outside the lane cgroup hold files under the slot.
    Escaped(Vec<u32>),
    /// The export is not `Exported`.
    ExportIncomplete(ExportState),
    /// A delete left bytes or holders.
    Unverified(Vec<String>),
    /// A durable write failed: the tick ended there.
    RowWriteFailed,
    /// The incarnation lock could not be taken or released: an I/O error, not a busy lock.
    LockFailed(String),
    /// A request file is there and could not be read: the tick ended before it, and no later
    /// request was applied around it.
    InboxUnreadable(String),
}

/// The result of one tick.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TickReport {
    /// When the reaper wants to fire next.
    pub(crate) next_fire: Secs,
    /// The next instant at which a fire would do anything on its own, with no request pending.
    /// A scheduler may skip idle periodic fires up to it, which changes nothing a fire would see.
    pub(crate) idle_until: Secs,
    /// What it did.
    pub(crate) actions: Vec<Action>,
    /// Why it stopped short, if it did.
    pub(crate) blocked: Option<Blocked>,
}

/// A rejected request and why, kept in `inbox/rejected/` for the coordinator to read back.
#[derive(Serialize, Deserialize)]
pub(crate) struct Rejection {
    /// The request.
    pub(crate) request: InboxRequest,
    /// The typed reason (`swept`, `refused`, or a lease reason).
    pub(crate) reason: String,
}

/// The digest of the contract files (declaration, manifest and the lease as it parses), which
/// the reaper records every time it writes them and compares at the start of every fire.
pub(crate) fn files_digest(store: &dyn NodeStore, lease: &Lease) -> String {
    digest(&[
        store.read(DECLARATION),
        store.read(MANIFEST),
        Some(serde_json::to_string(lease).expect("a lease serializes")),
    ])
}

/// Start the hash chain over a contract just written.
pub(crate) fn start_chain(row: &mut NodeRow, store: &dyn NodeStore, lease: &Lease) {
    let files = files_digest(store, lease);
    let head = digest(&[Some(String::new()), Some(files.clone())]);
    row.files_digest = files;
    row.chain_links = vec![head.clone()];
    row.chain_head = head;
}

/// Stage the link for the lease about to be written, when it changes the files: the row carries
/// it beside the chain, durably, before the lease is written. Staging again replaces what was
/// staged, so a second request in the same outage is over the head the disk knows, never over a
/// link that did not land. A chain that broke stages nothing, so a repair is never made quietly.
fn stage_chain(row: &mut NodeRow, store: &dyn NodeStore, lease: &Lease) {
    row.pending_link = None;
    if row.chain_broken {
        return;
    }
    let files = files_digest(store, lease);
    if files != row.files_digest {
        let link = digest(&[Some(row.chain_head.clone()), Some(files.clone())]);
        row.pending_link = Some(PendingLink { link, files });
    }
}

/// The staged lease is on the disk: the chain takes its link.
fn land_chain(row: &mut NodeRow) {
    if let Some(PendingLink { link, files }) = row.pending_link.take() {
        row.chain_links.push(link.clone());
        row.chain_head = link;
        row.files_digest = files;
    }
}

/// How the live files stand against the chain the row keeps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChainState {
    /// The files are as the reaper last recorded them, and the head is the digest of exactly
    /// them over the link in front of it.
    Whole,
    /// The files are the ones the reaper staged: its lease write landed and the link did not yet.
    Staged,
    /// Neither. A lane that rewrote the lease and the row's digest to match but left the links
    /// alone is here, as is a chain it planted.
    Broken,
}

/// Where the live files, digested as `live`, stand. This reads the last landed link and the one
/// staged; it does not authenticate earlier transitions, and a lane that put back the previous
/// reaper-written lease is indistinguishable from the reaper (named in the trace as a limit).
pub(crate) fn chain_state(row: &NodeRow, live: &str) -> ChainState {
    // The digest of `files` over the link in front of `after`: what a link must be.
    let link_over = |before: &[String], files: &str| {
        digest(&[
            Some(before.last().cloned().unwrap_or_default()),
            Some(files.to_owned()),
        ])
    };
    let landed = row
        .chain_links
        .split_last()
        .is_some_and(|(head, rest)| *head == link_over(rest, live));
    if live == row.files_digest && landed {
        return ChainState::Whole;
    }
    let staged = row.pending_link.as_ref().is_some_and(|pending| {
        live == pending.files && pending.link == link_over(&row.chain_links, live)
    });
    if staged {
        ChainState::Staged
    } else {
        ChainState::Broken
    }
}

/// Whether the live files are the reaper's own.
pub(crate) fn chain_consistent(row: &NodeRow, live: &str) -> bool {
    chain_state(row, live) != ChainState::Broken
}

fn reject(
    store: &mut dyn NodeStore,
    name: &str,
    request: InboxRequest,
    reason: &str,
    report: &mut TickReport,
) -> bool {
    let saved = save(
        store,
        &format!("{REJECTED}/{name}"),
        &Rejection {
            request,
            reason: reason.to_owned(),
        },
    )
    .is_ok();
    if saved {
        report
            .actions
            .push(Action::Rejected(name.to_owned(), reason.to_owned()));
    }
    saved
}

/// The holder name a tick takes the incarnation lock under.
pub(crate) const TICK_HOLDER: &str = "reaper-tick";

/// Run one fire of the reaper. A tick is single-flight: it holds the incarnation lock for its
/// whole run, and a fire that finds the lock held does nothing but ask to fire again.
pub(crate) fn tick(env: &mut TickEnv<'_>) -> TickReport {
    match env.store.try_lock(TICK_HOLDER) {
        Ok(true) => {}
        Ok(false) => {
            return TickReport {
                next_fire: env.now + env.timer_period,
                idle_until: env.now,
                actions: vec![Action::LockBusy],
                blocked: None,
            };
        }
        Err(error) => {
            // Not a busy lock: the lock could not be tried at all, and nothing ran.
            return TickReport {
                next_fire: env.now + env.timer_period,
                idle_until: env.now + env.timer_period,
                actions: Vec::new(),
                blocked: Some(Blocked::LockFailed(error)),
            };
        }
    }
    let mut report = tick_locked(env);
    if let Err(error) = env.store.unlock(TICK_HOLDER) {
        report.blocked.get_or_insert(Blocked::LockFailed(error));
    }
    report
}

/// A contract the reaper will not act on, recorded in the row: what the files hash to now, and
/// why. Nothing else is written and nothing is done.
fn refuse_contract(
    store: &mut dyn NodeStore,
    mut row: NodeRow,
    outcome: &str,
    now: Secs,
    period: Secs,
) -> TickReport {
    row.contract_digest = digest(&[store.read(DECLARATION), store.read(MANIFEST)]);
    row.last_outcome = Some(outcome.to_owned());
    row.sections.observation.node_revision += 1;
    row.sections.observation.node_reported_at = now;
    let _ = save(store, ROW, &row);
    TickReport {
        next_fire: now + period,
        idle_until: now + period,
        ..TickReport::default()
    }
}

/// Whether the manifest lists exactly the lane roots the declaration allocates, adopted flag
/// included. A manifest that lists fewer proves deletion of less than the lane holds, and an
/// empty one proves it of nothing.
fn manifest_matches(declaration: &Declaration, manifest: &Manifest) -> bool {
    let mut declared: Vec<(&str, bool)> = declaration
        .allocations
        .iter()
        .filter(|allocation| allocation.category != Category::Contract)
        .map(|allocation| (allocation.path.as_deref().unwrap_or(""), allocation.adopted))
        .collect();
    let mut listed: Vec<(&str, bool)> = manifest
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.adopted))
        .collect();
    declared.sort_unstable();
    listed.sort_unstable();
    !declared.is_empty() && declared.iter().all(|(path, _)| !path.is_empty()) && declared == listed
}

fn tick_locked(env: &mut TickEnv<'_>) -> TickReport {
    let mut report = TickReport::default();
    let now = env.now;
    let (Some(row), Some(declaration), Some(manifest)) = (
        load::<NodeRow>(env.store, ROW),
        load::<Declaration>(env.store, DECLARATION),
        load::<Manifest>(env.store, MANIFEST),
    ) else {
        // Fail closed: a contract the reaper cannot read is never acted on. If the row is there,
        // record what the files hash to, so the coordinator's anchor shows the difference.
        if let Some(mut row) = load::<NodeRow>(env.store, ROW) {
            row.contract_digest = digest(&[env.store.read(DECLARATION), env.store.read(MANIFEST)]);
            row.last_outcome = Some("contract_unreadable".to_owned());
            row.sections.observation.node_revision += 1;
            row.sections.observation.node_reported_at = now;
            let _ = save(env.store, ROW, &row);
        }
        report.next_fire = now + env.timer_period;
        report.idle_until = report.next_fire;
        return report;
    };
    if !manifest_matches(&declaration, &manifest) {
        let period = declaration.policy.poll_interval.max(1);
        return refuse_contract(env.store, row, "manifest_inconsistent", now, period);
    }
    let mut ctx = env.with_policy(&declaration.policy);
    run_tick(&mut ctx, row, &declaration, &manifest)
}

/// One fire over a readable contract, on the policy that contract pins.
fn run_tick(
    ctx: &mut TickCtx<'_>,
    mut row: NodeRow,
    declaration: &Declaration,
    manifest: &Manifest,
) -> TickReport {
    let mut report = TickReport::default();
    let now = ctx.now;
    let policy = ctx.policy;
    let foreign = declaration.incarnation != ctx.incarnation
        || load::<Credential>(ctx.store, NODE_CREDENTIAL)
            .is_some_and(|c| c.incarnation != ctx.incarnation);
    if foreign {
        row.last_outcome = Some("foreign_incarnation".to_owned());
        row.sections.observation.node_revision += 1;
        let _ = save(ctx.store, ROW, &row);
        report.next_fire = now + policy.poll_interval.max(1);
        report.idle_until = report.next_fire;
        return report;
    }
    // Fail closed on a pinned policy whose own numbers are inconsistent: it is never acted on,
    // and the row says why.
    if let Err(detail) = policy.validate_numbers() {
        row.last_outcome = Some(format!("policy_invalid: {detail}"));
        row.contract_digest = digest(&[ctx.store.read(DECLARATION), ctx.store.read(MANIFEST)]);
        row.sections.observation.node_revision += 1;
        row.sections.observation.node_reported_at = now;
        let _ = save(ctx.store, ROW, &row);
        report.next_fire = now + policy.poll_interval.max(1);
        report.idle_until = report.next_fire;
        return report;
    }
    // The lease is read from its own file and from nowhere else: a missing or corrupt one is
    // never replaced by the copy in the row, which step (6) would then write back over the
    // evidence. The reaper does nothing until a lease it can read is there.
    let Some(mut lease) = load::<Lease>(ctx.store, LEASE) else {
        return refuse_contract(
            ctx.store,
            row,
            "lease_unreadable",
            now,
            policy.poll_interval.max(1),
        );
    };
    // A lease that times another incarnation (left in the directory, or planted) never starts a
    // teardown of this one.
    if lease.incarnation != ctx.incarnation {
        row.last_outcome = Some("foreign_lease".to_owned());
        row.sections.observation.node_revision += 1;
        row.sections.observation.node_reported_at = now;
        let _ = save(ctx.store, ROW, &row);
        report.next_fire = now + policy.poll_interval;
        report.idle_until = report.next_fire;
        return report;
    }
    // Tamper evidence, not a barrier: files that read other than as this reaper last wrote them
    // break the chain for good. The reaper goes on acting on what the files say (the contract
    // boundary decides what a lane can reach), and the coordinator is told.
    if !row.files_digest.is_empty() && !row.chain_broken {
        match chain_state(&row, &files_digest(ctx.store, &lease)) {
            // A link was staged for a lease that never landed: nothing of it stands, and the
            // requests that wanted it are still in the inbox.
            ChainState::Whole => row.pending_link = None,
            // The lease landed and the tick died before the row was told: the link lands now.
            ChainState::Staged => land_chain(&mut row),
            ChainState::Broken => row.chain_broken = true,
        }
    }
    let before = serde_json::to_string(&(&row, &lease)).expect("a row serializes");

    row.reaper.armed = true;
    row.reaper.last_fire = now;
    let boot = ctx.host.boot_id();
    match row.sections.machine.boot_id.as_deref() {
        Some(known) if known != boot => {
            row.sections.machine.reboots += 1;
            row.sections.machine.boot_id = Some(boot);
            report.actions.push(Action::Rebooted);
        }
        None => row.sections.machine.boot_id = Some(boot),
        _ => {}
    }

    // W0, step (1): a leftover attempt or an open window means the holder of the lock is gone.
    if export::w0(ctx, &mut row, &mut report).is_err() {
        return write_failed(ctx, report);
    }
    // Any failed durable write ends the tick, a rejection that cannot be written and a request
    // that cannot be removed included: nothing later runs, deletion least of all.
    let Ok(consumed) = apply_inbox(ctx, &mut row, &mut lease, &mut report) else {
        return write_failed(ctx, report);
    };
    if !consumed.is_empty() {
        // What the requests did is durable before the requests go: a write that fails here
        // leaves every one of them in the inbox for the next fire. The new lease's link is staged
        // in the same row write, before the lease is written, so a tick that dies after either
        // of the two leaves the disk at a state the row knows; the link lands once the lease has.
        stage_chain(&mut row, ctx.store, &lease);
        if export::commit(ctx, &mut row).is_err() || save(ctx.store, LEASE, &lease).is_err() {
            return write_failed(ctx, report);
        }
        land_chain(&mut row);
        for path in consumed {
            if ctx.store.remove(&path).is_err() {
                return write_failed(ctx, report);
            }
        }
    }
    read_allocations(ctx, &mut row);
    if drive(ctx, &mut row, declaration, manifest, &lease, &mut report).is_err() {
        return write_failed(ctx, report);
    }
    // The harvest runs after everything the tick did, and before step (6).
    if row.sections.export.harvest.covers.is_some()
        && export::harvest(ctx, &mut row, declaration, &mut report).is_err()
    {
        return write_failed(ctx, report);
    }
    // Step (6): the label that waits for the horizon, then the row and lease.
    export::mark_stranded(&mut row, ctx.clock.now().max(now), &lease, &mut report);

    row.sections.lease = Some(lease.clone());
    row.contract_digest = digest(&[ctx.store.read(DECLARATION), ctx.store.read(MANIFEST)]);
    let end = ctx.clock.now().max(now);
    report.next_fire = next_fire(&row, &lease, policy, end);
    report.idle_until = if report.actions.is_empty() && report.blocked.is_none() {
        idle_until(&row, &lease, policy, end)
    } else {
        report.next_fire
    };
    row.reaper.next_fire = report.next_fire;
    if serde_json::to_string(&(&row, &lease)).expect("a row serializes") != before {
        row.sections.observation.node_revision += 1;
        row.sections.observation.node_reported_at = now;
    }
    // The last writes of the tick are checked like every other: the lease, then the row that
    // refers to it. A tick that could not write them says so instead of reporting success.
    if save(ctx.store, LEASE, &lease).is_err() || save(ctx.store, ROW, &row).is_err() {
        report.blocked = Some(Blocked::RowWriteFailed);
        report.idle_until = report.next_fire; // a tick that could not write is not idle
    }
    report
}

/// A durable write failed: no later step runs, step (6) included, and nothing the tick held in
/// memory is persisted. The lock is released by the caller.
fn write_failed(ctx: &mut TickCtx<'_>, mut report: TickReport) -> TickReport {
    if !matches!(report.blocked, Some(Blocked::InboxUnreadable(_))) {
        report.blocked = Some(Blocked::RowWriteFailed);
    }
    // Fire again one poll after the tick ended, not after it began: a tick that spent time before
    // it failed must not ask to be woken in the past, and one that could not write must not leave
    // the scheduler with a default of zero.
    report.next_fire = ctx.clock.now().max(ctx.now) + ctx.policy.poll_interval;
    report.idle_until = report.next_fire;
    report
}

fn apply_inbox(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    lease: &mut Lease,
    report: &mut TickReport,
) -> Result<Vec<String>, WriteFailed> {
    let mut consumed: Vec<String> = Vec::new();
    let mut names = ctx.store.list(INBOX);
    // Requests apply in the order of the sequence their file name carries, not directory order.
    names.sort_by_key(|name| {
        let sequence = name
            .split('-')
            .next()
            .and_then(|digits| digits.parse::<u64>().ok())
            .unwrap_or(u64::MAX);
        (sequence, name.clone())
    });
    for name in names {
        let path = format!("{INBOX}/{name}");
        // A file that vanished between the listing and the read has nothing to apply and is left
        // for the next fire. One that is there and cannot be read ends the tick, so no later
        // request is applied around it. One whose bytes are not a request, text or not, is never
        // silently dropped: it is kept beside the rejections with its own bytes, and a copy that
        // cannot be written ends the tick.
        let (parsed, raw) = match ctx.store.inspect(&path) {
            Found::Missing => continue,
            Found::Failed(_) => {
                report.blocked = Some(Blocked::InboxUnreadable(path));
                return Err(WriteFailed);
            }
            Found::NotText(bytes) => (None, bytes),
            Found::Text(text) => (
                serde_json::from_str::<InboxRequest>(&text).ok(),
                text.into_bytes(),
            ),
        };
        let Some(request) = parsed else {
            ctx.store
                .write_bytes(&format!("{REJECTED}/{name}.unreadable"), &raw)
                .map_err(|_| WriteFailed)?;
            report
                .actions
                .push(Action::Rejected(name.clone(), "unreadable".to_owned()));
            consumed.push(path);
            continue;
        };
        let now = ctx.now;
        let outcome: Result<(), String> = match &request {
            InboxRequest::Begin => {
                if row.swept {
                    Err("swept".to_owned())
                } else if row.refused {
                    Err("refused".to_owned())
                } else if row.teardown_start.is_some() || now >= lease.effective {
                    Err("teardown_due".to_owned())
                } else {
                    row.begun_at.get_or_insert(now);
                    Ok(())
                }
            }
            InboxRequest::Refuse => {
                if row.swept {
                    Err("swept".to_owned())
                } else if row.begun_at.is_some() {
                    Err("already begun".to_owned())
                } else {
                    row.refused = true;
                    Ok(())
                }
            }
            InboxRequest::Stop => {
                if row.swept || row.refused {
                    Err("nothing to stop".to_owned())
                } else if row.begun_at.is_none() {
                    row.refused = true; // never delivered a lane: nothing to quiesce or export
                    Ok(())
                } else {
                    row.teardown_start.get_or_insert(now);
                    Ok(())
                }
            }
            InboxRequest::Renew { .. } if row.teardown_start.is_some() => {
                Err(Reason::RenewalAfterTeardown.to_string())
            }
            InboxRequest::Renew { new_ours } => lease
                .renew(now, *new_ours, ctx.policy)
                .map(|renewed| *lease = renewed)
                .map_err(|reason| reason.to_string()),
            InboxRequest::Revise { skew } => lease
                .with_skew(now, *skew, ctx.policy)
                .map(|revised| *lease = revised)
                .map_err(|reason| reason.to_string()),
        };
        match outcome {
            Ok(()) => {
                // A lease that moved the expiry out past the warning window needs its warning
                // again at the new expiry.
                if matches!(
                    request,
                    InboxRequest::Renew { .. } | InboxRequest::Revise { .. }
                ) && now < lease.effective - ctx.policy.warn_lead
                {
                    row.warned = false;
                }
                report.actions.push(Action::Applied(name.clone()));
            }
            Err(reason) => {
                if !reject(ctx.store, &name, request, &reason, report) {
                    // The rejection is not durable: the request stays for the next fire, and
                    // so does every later one, which must not be applied around it.
                    return Err(WriteFailed);
                }
            }
        }
        consumed.push(path);
    }
    Ok(consumed)
}

fn read_allocations(ctx: &mut TickCtx<'_>, row: &mut NodeRow) {
    for allocation in &mut row.sections.allocations {
        if allocation.state != AllocState::Live || allocation.category == Category::Contract {
            continue;
        }
        let Some(path) = allocation.path.clone() else {
            continue;
        };
        match ctx.host.measure(&path) {
            Ok(bytes) => {
                allocation.referenced = Measured::Bytes(bytes);
                allocation.allocated = Measured::Bytes(bytes);
                allocation.last_known_referenced = Some(bytes);
            }
            Err(error) => {
                allocation.referenced = Measured::Gap(error.clone());
                allocation.allocated = Measured::Gap(error);
            }
        }
    }
}

fn drive(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    declaration: &Declaration,
    manifest: &Manifest,
    lease: &Lease,
    report: &mut TickReport,
) -> Result<(), WriteFailed> {
    let now = ctx.now;
    if row.swept || row.refused {
        clean_up(ctx, row, manifest, report);
        return Ok(());
    }
    if row.begun_at.is_none() {
        if now >= row.contract_written_at + ctx.policy.sweep_after {
            row.swept = true; // terminal, and recorded before anything is deleted
            export::commit(ctx, row)?;
            report.actions.push(Action::Swept);
            clean_up(ctx, row, manifest, report);
        }
        return Ok(());
    }
    if row.teardown_start.is_none() && now >= lease.effective {
        row.teardown_start = Some(lease.effective);
    }
    if row.teardown_start.is_none() {
        let warn_at = lease.effective - ctx.policy.warn_lead;
        if !row.warned && now >= warn_at {
            let handoff = declaration.output_abs(&declaration.handoff);
            // The warning is recorded only once it was written: a write that failed is tried
            // again at the next fire.
            if ctx.host.write_text(&handoff, "EXPIRING").is_ok() {
                row.warned = true;
                report.actions.push(Action::Warned);
            }
        }
        return Ok(());
    }
    teardown(ctx, row, declaration, manifest, lease, report)
}

fn lane_roots(manifest: &Manifest) -> Vec<String> {
    manifest
        .entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect()
}

fn teardown(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    declaration: &Declaration,
    manifest: &Manifest,
    lease: &Lease,
    report: &mut TickReport,
) -> Result<(), WriteFailed> {
    let roots = lane_roots(manifest);
    // An exported incarnation never opens another window: a restart after delete began resumes
    // delete from the manifest and never exports again.
    if row.sections.export.state != ExportState::Exported
        && export::window_due(row, ctx.clock.now(), lease, ctx.policy)
    {
        export::run_window(ctx, row, declaration, lease, &roots, report)?;
    }
    if row.sections.export.state != ExportState::Exported {
        if report.blocked.is_none() {
            row.last_outcome = Some("export_incomplete".to_owned());
            report.blocked = Some(Blocked::ExportIncomplete(row.sections.export.state));
        }
        return Ok(());
    }
    row.sections.teardown_phase = TeardownPhase::Deleting;
    delete_and_verify(ctx, row, &roots, report, true)
}

fn delete_and_verify(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    roots: &[String],
    report: &mut TickReport,
    track_phase: bool,
) -> Result<(), WriteFailed> {
    if row.sections.teardown_disk == DiskState::NotStarted
        || row.sections.teardown_disk == DiskState::PendingDelete
    {
        for allocation in &mut row.sections.allocations {
            if allocation.category != Category::Contract && allocation.state != AllocState::Released
            {
                allocation.state = AllocState::PendingDelete;
            }
        }
        row.sections.teardown_disk = DiskState::PendingDelete;
        // Frozen holders keep their descriptors, so the lane is killed before its files go.
        let _ = ctx.host.kill_lane();
        // The delete has one budget for every root, on the monotonic clock. A step that cannot
        // finish inside what is left is abandoned: what it left is retried at the next fire.
        let started = ctx.mono.now();
        let mut abandoned = false;
        for root in roots {
            let left = ctx.policy.delete - (ctx.mono.now() - started);
            if left <= 0
                || ctx
                    .host
                    .remove_tree_within(root, left)
                    .is_err_and(|e| is_abandoned(&e))
            {
                abandoned = true;
                break;
            }
        }
        if abandoned {
            row.last_outcome = Some("delete_unverified".to_owned());
            report.blocked = Some(Blocked::Unverified(vec![
                "the delete ran out of its budget; the rest is retried at the next fire".to_owned(),
            ]));
            if track_phase {
                export::commit(ctx, row)?;
            }
            return Ok(()); // still pending: nothing is claimed
        }
        row.sections.teardown_disk = DiskState::DeletedUnverified;
        if track_phase {
            row.sections.teardown_phase = TeardownPhase::Verifying;
            // W3: delete finished.
            export::commit(ctx, row)?;
        }
        report.actions.push(Action::Deleted);
    }
    // Verify, or retry the delete of whatever is left.
    let mut left: Vec<String> = Vec::new();
    let verify_started = ctx.mono.now();
    for root in roots {
        let budget = ctx.policy.verify - (ctx.mono.now() - verify_started);
        if budget <= 0 {
            left.push(format!("{root}: not verified inside the verify budget"));
            continue;
        }
        let bytes = match ctx.host.measure_within(root, budget) {
            Ok(bytes) => bytes,
            Err(error) => {
                // Not measured, so not proven: never read as zero.
                left.push(format!("{root}: {error}"));
                continue;
            }
        };
        let holders = ctx.host.holders(root);
        if bytes != 0 || !holders.is_empty() {
            left.push(format!("{root}: {bytes} B, holders {holders:?}"));
            let retry = ctx.policy.verify - (ctx.mono.now() - verify_started);
            if retry > 0 {
                let _ = ctx.host.remove_tree_within(root, retry);
            }
        }
    }
    if left.is_empty() {
        let first = row.sections.teardown_disk != DiskState::DeletedVerified;
        for allocation in &mut row.sections.allocations {
            if allocation.category != Category::Contract {
                allocation.state = AllocState::Released;
            }
        }
        row.sections.teardown_disk = DiskState::DeletedVerified;
        if track_phase {
            row.sections.teardown_phase = TeardownPhase::TornDown;
        }
        row.last_outcome = Some("deleted_verified".to_owned());
        if first {
            report.actions.push(Action::Verified);
        }
    } else {
        row.sections.teardown_disk = DiskState::DeletedUnverified;
        row.last_outcome = Some("delete_unverified".to_owned());
        report.blocked = Some(Blocked::Unverified(left));
    }
    if track_phase {
        // W3: verify finished (or could not prove zero).
        export::commit(ctx, row)?;
    }
    Ok(())
}

fn clean_up(
    ctx: &mut TickCtx<'_>,
    row: &mut NodeRow,
    manifest: &Manifest,
    report: &mut TickReport,
) {
    // A swept or refused incarnation keeps converging to verified zero on every later fire: a
    // verb that somehow finished after the sweep cannot leave bytes behind a finished timer.
    let roots = lane_roots(manifest);
    if row.refused && row.sections.teardown_disk != DiskState::DeletedVerified {
        report.actions.push(Action::Refused);
    }
    let _ = delete_and_verify(ctx, row, &roots, report, false);
    if row.sections.teardown_disk == DiskState::DeletedVerified {
        row.last_outcome = Some(if row.swept { "swept" } else { "refused" }.to_owned());
    }
}

fn idle_until(row: &NodeRow, lease: &Lease, policy: &PlacementPolicy, now: Secs) -> Secs {
    let far = now + 1_000_000_000;
    if row.swept || row.refused {
        return now; // convergence re-verifies on every fire
    }
    if finished(row) {
        return far;
    }
    let mut next = far;
    if row.begun_at.is_none() && !row.swept && !row.refused {
        next = next.min(row.contract_written_at + policy.sweep_after);
    } else if row.teardown_start.is_none() {
        next = next.min(lease.effective);
        if !row.warned {
            next = next.min(lease.effective - policy.warn_lead);
        }
    } else {
        next = now; // teardown is under way: every fire matters
    }
    next.max(now)
}

fn finished(row: &NodeRow) -> bool {
    row.sections.teardown_disk == DiskState::DeletedVerified
}

fn next_fire(row: &NodeRow, lease: &Lease, policy: &PlacementPolicy, end: Secs) -> Secs {
    // Future by construction: the tick's end plus one poll interval, brought earlier only by a
    // phase boundary that lies strictly after the end.
    let mut next = end + policy.poll_interval;
    if !finished(row) {
        if row.begun_at.is_none() && !row.swept && !row.refused {
            let due = row.contract_written_at + policy.sweep_after;
            if due > end {
                next = next.min(due);
            }
        } else if row.teardown_start.is_none() {
            for boundary in [lease.effective - policy.warn_lead, lease.effective] {
                if boundary > end {
                    next = next.min(boundary);
                }
            }
        }
    }
    next
}
