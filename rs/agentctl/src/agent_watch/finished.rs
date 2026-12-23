//! Finished stamps and parked notice holds, judged by one full pass.
//!
//! The pass owns only the evidence: which lanes it proved finished,
//! which it proved working or idle on a newer turn, and how much input
//! each harness held. The stamp itself is the registry transaction in
//! the control layer, which rechecks the token, lifecycle, record
//! standing and designation under its locks, reads the queue by send
//! kind, and rehomes every recorded report in the same write. This
//! module never rewrites an edge itself, because a stamp without the
//! rewrites is exactly the state the invariant forbids.
//!
//! Pass order matters more than any single rule here. Stamping runs
//! after the episodes are judged and before recipients are decided,
//! so the control view rebuilt after it doesn't route this pass's
//! notices to a lane this pass finished.

use super::*;
use crate::subagents::{
    queue_phase_scan, Finished, FinishedTransaction, QueuePhase, QueuePhaseScan,
};

/// Whether two stamps name the same finish, by the per-kind rule the
/// stamp type carries: a verdict's turn stamps decide where both
/// exist, else its words decide and its turn ends must not disagree,
/// with `since` left out because a late turn end can move it. A dead
/// stamp is the same exactly while its episode's `since` stands.
pub(crate) fn same_finished_stamp(existing: &Finished, proposed: &Finished) -> bool {
    existing.same_finish(proposed)
}

/// A finished stamp on its way to the control layer's transaction.
/// The stamp type itself is crate-private, and [`Probe`] isn't, so
/// this carries it without making the record shape public.
#[derive(Clone, Debug)]
pub struct StampRequest(pub(crate) Finished);

/// What that transaction did, carried the same way.
#[derive(Debug)]
pub struct StampOutcome(pub(crate) FinishedTransaction);

/// One agent as this pass's control view sees it. The watcher keeps
/// its own narrow copy, rather than the control layer's node, so a
/// probe without a registry can still be a test fixture and the
/// derivation stays in one place in the control layer.
#[derive(Clone, Debug, Default)]
pub struct ControlFact {
    /// Registered name.
    pub(crate) name: String,
    /// Current record token.
    pub(crate) token: String,
    /// Record lifecycle, raw.
    pub(crate) lifecycle: String,
    /// The record says standing. A `--standing` watcher flag is
    /// deliberately not read here, since a tree reader can't see it.
    pub(crate) standing: bool,
    /// When a parked lane's review comes due.
    pub(crate) parked_review_at: Option<f64>,
    /// The decoded finished stamp, when one stands.
    pub(crate) finished: Option<Finished>,
    /// A departure marker names the current token.
    pub(crate) departing: bool,
    /// The live agent its recorded `managed_by` edge resolves to.
    pub(crate) recorded_manager: Option<String>,
    /// The live agent a parked lane's remembered edge resolves to.
    /// Ordinary parking clears the recorded edge, so this memory is
    /// what names a finished manager for a normally parked report.
    pub(crate) parked_manager: Option<String>,
    /// The name an in-registry `managed_by` edge carries when no live
    /// record answers to its token: archived, removed, or unreadable.
    pub(crate) recorded_manager_absent: Option<String>,
    /// Whom the role walk would tell about this lane, before the
    /// configured coordinator replaces the designated one as the sink.
    pub(crate) recipient: Option<String>,
}

/// The control view one pass judges from, designation included. It's
/// read on every pass, never once at startup.
#[derive(Clone, Debug, Default)]
pub struct ControlFacts {
    /// The designated coordinator's current name.
    pub(crate) designated: Option<String>,
    /// Every readable record, in the control view's order.
    pub(crate) nodes: Vec<ControlFact>,
}

impl ControlFacts {
    pub(crate) fn node(&self, name: &str) -> Option<&ControlFact> {
        self.nodes.iter().find(|node| node.name == name)
    }
}

/// What one successful full pass proved about one lane. A lane the
/// pass couldn't judge — unreadable screen or log, or a view scrolled
/// up over the condition it seemed to show — produces no proof at
/// all, so nothing here can stamp or clear on a guess. Unchecked
/// lanes, cloud lanes and the quick check don't reach this either:
/// only `update_episode_proved` builds one, and only for a lane it judged.
#[derive(Clone, Debug)]
pub(super) struct PassProof {
    pub(super) agent: String,
    pub(super) status: String,
    /// The episode the pass found, when it found one.
    pub(super) kind: Option<EpisodeKind>,
    /// The line proving that episode, a verdict included.
    pub(super) detail: String,
    /// The episode's clock.
    pub(super) since: Option<f64>,
    /// Whether the episode had come due.
    pub(super) due: bool,
    /// When the newest turn started, and only that: never progress,
    /// and never a headless turn number.
    pub(super) turn_stamp: Option<f64>,
    pub(super) turn_end: Option<f64>,
    /// The record token captured when the lane was checked.
    pub(super) token: Option<String>,
    /// Whether a verdict here is proof enough to stamp, rather
    /// than a marker an unrecognised TUI may only have echoed.
    pub(super) verdict_proof: bool,
    /// Consecutive full passes that read the lane working.
    pub(super) working_passes: u32,
}

/// The stamp `proof` earns, when it earns one. A verdict stamps on
/// the first pass that proves it, since a lane that said it's done is
/// done whether or not its notice is due. A dead harness stamps only
/// once its episode is due, because classification calls a harness
/// dead the moment it's gone. Everything else — idle without a
/// verdict, an API error, a stall, a prompt — proves nobody ended
/// the work.
fn proposed_stamp(proof: &PassProof, options: &WatchAgentsOptions) -> Option<Finished> {
    let since = proof.since?;
    match proof.kind {
        Some(EpisodeKind::ChildDone) => Some(Finished::verdict(
            blocked_verdict(&proof.detail, options),
            since,
            proof.turn_stamp,
            proof.turn_end,
            verdict_text(&proof.detail, options),
        )),
        Some(EpisodeKind::Dead) if proof.due => Some(Finished::dead(since)),
        _ => None,
    }
}

/// Whether `proof` is a newer turn than the one `existing` stamped.
/// Every comparison here is between times that measure the same
/// kind of thing, because a stamp's turn stamp is only ever when a
/// turn started: starts decide where both reads name one, a start
/// after the stamped turn's end is a turn that began since, and
/// ends decide the rest. Progress alone never enters, so the same
/// idle turn can't read as newer when a transcript starts naming a
/// prompt it didn't name before. A screen-only lane names neither,
/// so idleness alone can't prove its turn is new; only sustained
/// work can, which the caller judges separately.
fn newer_turn(existing: &Finished, proof: &PassProof) -> bool {
    if let (Some(old), Some(new)) = (existing.turn_stamp, proof.turn_stamp) {
        return new > old;
    }
    if let (Some(end), Some(start)) = (existing.turn_end, proof.turn_stamp) {
        if start > end {
            return true;
        }
    }
    match (existing.turn_end, proof.turn_end) {
        (Some(old), Some(new)) => new > old,
        // The stamp kept no end, so an end materially after the
        // episode ran is a turn that happened since, not the stamped
        // turn adopted late.
        (None, Some(new)) => new > existing.since + CLOCK_SLACK_SECONDS,
        _ => false,
    }
}

/// Whether `proof` still names the stamped turn itself: its newest
/// turn started no later than the stamped turn started, or no later
/// than that turn ended. A status that flickers through `working`
/// inside one idle turn carries exactly this identity, however many
/// passes the flicker lasts.
fn same_turn(existing: &Finished, proof: &PassProof) -> bool {
    let Some(start) = proof.turn_stamp else {
        return false;
    };
    existing.turn_stamp.is_some_and(|old| start <= old)
        || existing.turn_end.is_some_and(|end| start <= end)
}

/// Whether a later pass clears `existing` on its own evidence. Work
/// has to be sustained across two full passes and mustn't still
/// name the stamped turn, because one `working` reading is the
/// flicker the episode code already distrusts; a dead stamp needs
/// only the sustained work, since a harness that's back is back
/// whatever turn it resumed. Idle clears only on a newer turn.
/// What the queue delivered meanwhile is judged beside this, so a
/// lane working through a watcher digest keeps its stamp.
fn proof_clears(existing: &Finished, proof: &PassProof) -> bool {
    if proof.status == "working" {
        return proof.working_passes >= 2
            && (existing.kind == "dead" || !same_turn(existing, proof));
    }
    matches!(proof.status.as_str(), "idle" | "done") && newer_turn(existing, proof)
}

/// One lane's queue in every phase, or `None` where nobody can
/// name the queue at all. An unreadable document rides in the scan
/// beside the readable ones rather than hiding them, so each
/// caller keeps its own fail-safe: a proving document still
/// withdraws a finish, while a stamp won't be kept on a queue
/// nobody could read whole. Every caller here asks about crossed
/// work only after its `anchor` — [`crossed_work`] for work, the
/// same cutoff for the notices digest accounting groups, and the
/// transaction's phase and date rule for unknowns — so the scan
/// skips the crossed history that anchor rules out unread.
fn scan_queue(probe: &dyn Probe, agent: &str, now: f64, anchor: f64) -> Option<QueuePhaseScan> {
    Some(queue_phase_scan(
        &probe.agent_queue(agent)?,
        now,
        Some(anchor),
    ))
}

/// Work that crossed the delivery barrier, in whichever phase it
/// stands now. Claimed work counts whatever its stamps say about
/// the anchor, because a claim may still be typing. The rest is
/// dated, since the queue keeps processed and failed work long
/// after the turn they ran in, and a stranded paste goes by the
/// typing that left it in the composer rather than by a queueing
/// that can come long before the stamped turn, by as long as it waited.
/// `work_after` takes no pending work but a stranded paste, so
/// naming the phase can't turn a held queue into crossed work.
fn crossed_work(scan: &QueuePhaseScan, anchor: f64) -> Vec<String> {
    let mut work: Vec<String> = scan
        .items
        .iter()
        .filter(|item| item.work && item.phase == QueuePhase::Inflight)
        .map(|item| item.id.clone())
        .collect();
    for id in scan.work_after(
        anchor,
        &[
            QueuePhase::Pending,
            QueuePhase::Processed,
            QueuePhase::Failed,
        ],
    ) {
        if !work.contains(&id) {
            work.push(id);
        }
    }
    work
}

/// One turn since a stamp, as the interval a delivery must fall
/// in to explain it: after the previous turn ended, and no later
/// than this turn's prompt where it still runs or its end where it
/// doesn't.
struct TurnSince {
    previous_end: f64,
    deadline: f64,
}

/// The turns the transcript proves after the stamped one, or
/// `None` where the bounded tail can't prove the list whole.
///
/// Coverage comes first, and it's what stops enough notices from
/// outnumbering every turn the tail can still show. The tail
/// reads only the last few megabytes, so a lane with many turns
/// since its stamp loses the earliest ends; counting what
/// survives would let a handful of digests explain turns nobody
/// can see any more. A tail whose oldest end reaches the stamped
/// turn covers the whole period instead, since ends arrive in
/// transcript order and nothing after the oldest one scrolled
/// out. A stamp with no turn end anchors its ends on its `since`
/// plus the slack [`newer_turn`] allows, so the stamped turn's
/// own end, adopted late, isn't counted as a new turn, while
/// coverage still has to reach `since` itself. An open turn no
/// prompt names is unknown rather than absent, for the same
/// reason: output after the newest end is a turn, and a scan that
/// can't date it can't explain it either.
fn turns_since_stamp(observation: &Observation, existing: &Finished) -> Option<Vec<TurnSince>> {
    let activity = observation
        .transcript
        .as_ref()
        .filter(|activity| activity.error.is_none())?;
    let coverage = existing.turn_end.unwrap_or(existing.since);
    let oldest = activity
        .turn_ends
        .iter()
        .map(|end| end.at)
        .fold(None, |held: Option<f64>, at| {
            Some(held.map_or(at, |held| held.min(at)))
        })?;
    if oldest > coverage {
        return None;
    }
    let anchor = existing
        .turn_end
        .unwrap_or(existing.since + CLOCK_SLACK_SECONDS);
    // A screen-only stamp never learned its turn's end, and the
    // slack past `since` only says an end adopted in that window
    // doesn't prove a newer turn — it can't enumerate the turns
    // either. A turn that ended in the window may be the stamped
    // one arriving late in the tail, or work typed at the pane
    // minutes after the verdict; dropping it let a later digest
    // explain the only turn left, so the typed work read as
    // explained and the stamp stood. Refuse the accounting while
    // such an end exists: nothing explains the lane's turns, and
    // a stamp it would otherwise lose clears.
    if existing.turn_end.is_none()
        && activity
            .turn_ends
            .iter()
            .any(|end| end.at > coverage && end.at <= anchor)
    {
        return None;
    }
    let mut ends: Vec<f64> = activity
        .turn_ends
        .iter()
        .map(|end| end.at)
        .filter(|at| *at > anchor)
        .collect();
    ends.sort_by(f64::total_cmp);
    let mut turns = Vec::new();
    let mut previous = coverage;
    for end in ends {
        turns.push(TurnSince {
            previous_end: previous,
            deadline: end,
        });
        previous = end;
    }
    // The newest prompt starts a turn no end has closed only when
    // it arrived after the stamped turn and after every end since.
    // Prompt identity decides, never progress or screen stillness,
    // so bookkeeping and a ticking timer can't invent a turn.
    let open = activity.prompt_at.filter(|prompt| {
        *prompt > coverage && activity.turn_ends.iter().all(|end| *prompt > end.at)
    });
    if activity.turn_open
        && open.is_none()
        && activity.last_progress_at.is_some_and(|at| at > anchor)
    {
        return None;
    }
    if let Some(prompt) = open {
        turns.push(TurnSince {
            previous_end: previous,
            deadline: prompt,
        });
    }
    Some(turns)
}

/// Inputs the harness itself holds, as the screen proves them,
/// and whether that count is exact. A screen may prove only that
/// one or more exist — Claude Code's hint and a bare Muse
/// heading do — so the count alone is a lower bound and a caller
/// that spends it as an exact one has to ask. Zero for a
/// headless lane, whose queue is the wrapper's own; zero is exact
/// whatever the screen parser says about a block that isn't there.
fn held_inputs(observation: &Observation) -> (usize, bool) {
    observation.screen.as_deref().map_or((0, true), |screen| {
        let turn = crate::turn_state::read_screen(screen);
        (turn.queued, turn.queued == 0 || turn.queued_exact)
    })
}

/// Whether everything since the stamped turn was a notice or
/// other input that isn't work, turns included. The send path
/// already refuses to clear a stamp for a digest, and this is the
/// same judgement for the turns those digests started: without
/// it, a lane loses its stamp for reading its own mail, and loses
/// it again for sitting idle on the turn that mail created.
///
/// Counting notices against turns isn't enough, because it
/// slackens in three directions at once. A digest that hasn't run
/// yet still counts, two notices combined into one prompt count
/// twice, and enough notices outnumber every turn a bounded tail
/// can show, so each of those lets work typed at the pane read as
/// explained. The rule here therefore matches deliveries to
/// turns one by one. Members of one combined prompt are one
/// delivery, by the batch and input stamps their drainers wrote.
/// Inputs the harness still holds come off the newest deliveries
/// first, since a queued digest hasn't started anything yet. Each
/// turn then needs its own delivery, begun after the previous
/// turn ended and no later than this turn's prompt or end, and
/// the tail has to reach the stamped turn before any of it
/// counts at all.
///
/// That interval is deliberately conservative in one real case: a
/// digest typed into the harness's queue during one digest turn
/// and run as the next begins before the previous turn ended.
/// Thirty seconds of slack covers the ordinary queueing, and a
/// digest begun more than thirty seconds before that turn ended
/// explains neither turn, so the stamp clears. Digests are spaced
/// far wider than a digest turn runs, and wider slack can't tell
/// that queued digest from a typed turn a digest happened to
/// queue behind, which is exactly the slack being closed. A
/// claim stamp gets only clock slack at either boundary, while a
/// delivery nobody stamped a claim for is dated by its
/// confirmation, which can lag the prompt it caused by a drain's
/// checks and so earns more.
///
/// Only a confirmed delivery explains a turn at all, for either
/// lane kind. Work detection is rightly generous — anything that
/// may have been typed cancels or withdraws — but an inflight
/// digest may carry nothing but a claim written before any
/// typing, and a failed one is filed precisely because nobody
/// proved whether it arrived, so neither can explain a turn that
/// definitely ran. A failed digest the harness really took earns
/// its processed filing back on transcript proof, which is what
/// keeps this from costing more than a stamp that clears or waits
/// for that proof. Processed isn't absolute proof either: a
/// delivery confirmed only because the pane reported working
/// carries no verified submission, and requiring one would clear
/// stamps for ordinary digests on harnesses whose working wait
/// proves nothing, so confirmed is the line. A held count the
/// screen can't make exact explains nothing for the same reason:
/// if at least one input waits and nobody knows how many, every
/// processed digest could be among them.
///
/// A headless lane needs no turn matching, because its wrapper is
/// the only delivery path and a processed notice there is one the
/// harness started. A screen-only interactive lane has no tail to
/// bound anything with, so nothing explains its turns and a
/// stamp it would otherwise lose clears; that alarms sometimes,
/// where trusting the queue alone kept a stamp for ever however
/// much work somebody typed at the pane.
fn notices_only_since(
    probe: &dyn Probe,
    observation: &Observation,
    existing: &Finished,
    now: f64,
) -> bool {
    let anchor = existing.turn_end.unwrap_or(existing.since);
    let Some(scan) = scan_queue(probe, &observation.name, now, anchor) else {
        return false;
    };
    // An unreadable document refuses the accounting only where
    // its phase and date can't rule it out, by the transaction's
    // own dating: a broken filing from before the stamped turn
    // can't explain or hide anything since it, and refusing on
    // one at any age meant a single old corrupt document cleared
    // the lane's stamp for reading its mail, for ever. A pending
    // unknown answers to the same dating, because it may be a
    // stranded paste rather than work that's merely waiting. An
    // inflight claim, a pending or crossed document dated after
    // the turn (or undated), and a queue row nobody could place
    // still refuse, since each may be the work a digest would
    // otherwise explain.
    let unreadable_matters = scan
        .unreadable
        .iter()
        .any(|document| document.could_cancel(&[QueuePhase::Inflight], anchor, false));
    if unreadable_matters || !crossed_work(&scan, anchor).is_empty() {
        return false;
    }
    // One delivery per harness input, begun when its earliest
    // member was claimed, and confirmed ones alone: a pending
    // notice hasn't been confirmed, an inflight one hasn't
    // necessarily run, and a failed one may never have reached
    // the pane.
    let headless = observation.headless.is_some();
    let mut groups: Vec<(String, f64, bool)> = Vec::new();
    for item in &scan.items {
        if item.work || item.phase != QueuePhase::Processed || item.at <= anchor {
            continue;
        }
        match groups.iter_mut().find(|(group, ..)| *group == item.group) {
            Some((_, began, claimed)) => {
                *began = began.min(item.began_at);
                *claimed = *claimed || item.claimed;
            }
            None => groups.push((item.group.clone(), item.began_at, item.claimed)),
        }
    }
    groups.sort_by(|left, right| left.1.total_cmp(&right.1));
    // A digest the harness still holds hasn't run, and the screen
    // can't say which held input it is, so the newest deliveries
    // are the ones that go. An inexact count can't be spent that
    // way at all, since it's only a lower bound.
    let (held, exact) = held_inputs(observation);
    if held > 0 && !exact {
        return false;
    }
    groups.truncate(groups.len().saturating_sub(held));
    if groups.is_empty() {
        return false;
    }
    if headless {
        return true;
    }
    let Some(turns) = turns_since_stamp(observation, existing) else {
        return false;
    };
    // Deliberate residuals: only the newest prompt is known, so a
    // closed turn's deadline is its end and a digest begun during
    // a typed turn can explain it where nothing shows it held; the
    // greedy earliest fit isn't a proof of optimal matching where
    // claimed and unclaimed slack differ. Both need transcript
    // facts this tail doesn't carry.
    let mut used = vec![false; groups.len()];
    for turn in &turns {
        let Some(index) = groups
            .iter()
            .enumerate()
            .position(|(index, (_, began, claimed))| {
                !used[index]
                    && *began >= turn.previous_end - 30.0
                    && *began <= turn.deadline + if *claimed { 5.0 } else { 180.0 }
            })
        else {
            return false;
        };
        used[index] = true;
    }
    true
}

/// Withdraw every pending finish whose lane got real work after the
/// verdict, judged from every phase of its queue after this pass's
/// drain and sweeps. A drain row says only how much it typed, never
/// what kind, and a headless wrapper delivers during the pass
/// without any row at all; the documents name both, by the same
/// phase scan and send-kind rule the stamp transaction uses.
/// Claimed work, a paste stranded in the composer, and work a
/// deadline filed failed count beside the confirmed kind, because
/// each may already be running or sitting where the harness will
/// take it next. Work that's merely waiting doesn't, a
/// proven-not-arrived requeue included: a held queue is news its
/// own alarm carries, not proof the lane took new work. This
/// composes with the transaction rather than repeating it: work the
/// transaction saw cancels the stamp there, and work that crossed
/// the barrier after classification stops the notice here, so
/// neither the record nor the recipient is told a working lane
/// finished. The undelivered-queue alarm beside a withdrawn finish
/// goes with it, episode included, since the queue it named moved.
/// A copy already formed into a batch is withdrawn from `pending`,
/// which drops it from the batch's next send; a copy already
/// standing in a recipient's queue can't be unsent and stays the
/// priced window it always was.
///
/// An unreadable document doesn't hide the rest of the queue, so a
/// proving document beside a broken one still withdraws the
/// finish. A broken document alone is unknown rather than proof
/// of work, though, and check-only and a queue nobody can name
/// withdraw nothing either; the finish stands until a later pass
/// can read something that settles it.
pub(super) fn withdraw_finishes_superseded_by_work(
    probe: &dyn Probe,
    state: &mut WatchState,
    now: f64,
    options: &WatchAgentsOptions,
) {
    if options.check_only {
        return;
    }
    let finishes: Vec<(String, f64)> = state
        .pending
        .iter()
        // A parked hold can't flush this pass, so it doesn't pay for
        // a queue scan either; the pass its review passes judges it.
        .filter(|notice| notice.kind == EpisodeKind::ChildDone && !notice_held(notice, now))
        .map(|notice| {
            (
                notice.agent.clone(),
                notice.turn_end_at.unwrap_or(notice.since),
            )
        })
        .collect();
    for (agent, anchor) in finishes {
        // This scan stands under no lock, and a drain can move an
        // item backward while it lists the lanes — a stranded claim
        // repended from inflight to the inbox, a failed filing
        // requeued — so one pass over the lanes can list each side
        // of the move at the moment the item isn't there. Work
        // either of two scans names withdraws, which closes the
        // ordinary move that settles into a counted phase between
        // the listings; the second scan runs only where the first
        // found nothing, since listing a queue's crossed history
        // again can't unfind work. It doesn't close everything. An
        // item still moving through both scans, one that moves
        // again during the second, and one a tombstone sets aside
        // on its way back to the inbox all stay the residual, and
        // the next pass's drain and stamp read them under their
        // locks.
        let found = |scan: Option<QueuePhaseScan>| {
            scan.is_some_and(|scan| !crossed_work(&scan, anchor).is_empty())
        };
        let crossed = found(scan_queue(probe, &agent, now, anchor))
            || found(scan_queue(probe, &agent, now, anchor));
        if !crossed {
            continue;
        }
        super::digest_ledger::withdraw_notices(state, "work-delivered", now, options, |notice| {
            notice.agent == agent
                && matches!(notice.kind, EpisodeKind::ChildDone | EpisodeKind::Stalled)
        });
        if let Some(memory) = state.agents.get_mut(&agent) {
            memory.undelivered = None;
        }
    }
}

/// One pass-report row for a stamp transaction's outcome. An
/// unreadable queue document isn't work, so it's named rather
/// than folded into a count, and so are the work-bearing items that
/// cancelled a verdict.
fn transaction_row(agent: &str, stamp: &Finished, outcome: FinishedTransaction) -> Value {
    let mut row = json!({
        "agent": agent,
        "kind": stamp.kind,
        "since": stamp.since,
    });
    match outcome {
        FinishedTransaction::Stamped {
            reports,
            warnings,
            unreadable,
            unreadable_queue,
        } => {
            row["outcome"] = json!("stamped");
            row["reports"] = json!(reports
                .iter()
                .map(|report| json!({
                    "name": report.name,
                    // Null is the deliberate-unowned marker, which is a
                    // destination the transaction chose, not a miss.
                    "destination": report.destination,
                }))
                .collect::<Vec<_>>());
            row["warnings"] = json!(warnings);
            row["unreadable"] = json!(unreadable);
            row["unreadable_queue"] = json!(unreadable_queue);
        }
        FinishedTransaction::AlreadyStamped {
            unreadable,
            unreadable_queue,
        } => {
            row["outcome"] = json!("already-stamped");
            row["unreadable"] = json!(unreadable);
            row["unreadable_queue"] = json!(unreadable_queue);
        }
        FinishedTransaction::CancelledByWork {
            items,
            queued_inputs,
            unreadable_queue,
        } => {
            row["outcome"] = json!("cancelled-by-work");
            row["items"] = json!(items);
            // A lower bound: a screen may prove only that one or
            // more inputs are queued, never an exact count.
            row["queued_inputs"] = json!(queued_inputs);
            row["unreadable_queue"] = json!(unreadable_queue);
        }
        FinishedTransaction::Exempt {
            reason,
            unreadable_queue,
        } => {
            row["outcome"] = json!("exempt");
            row["reason"] = json!(reason);
            row["unreadable_queue"] = json!(unreadable_queue);
        }
        FinishedTransaction::Changed {
            reason,
            unreadable_queue,
        } => {
            row["outcome"] = json!("changed");
            row["reason"] = json!(reason);
            row["unreadable_queue"] = json!(unreadable_queue);
        }
        FinishedTransaction::NoRecord { unreadable_queue } => {
            row["outcome"] = json!("no-record");
            row["unreadable_queue"] = json!(unreadable_queue);
        }
        FinishedTransaction::Unjudged {
            reason,
            unreadable_queue,
        } => {
            row["outcome"] = json!("unjudged");
            row["reason"] = json!(reason);
            row["unreadable_queue"] = json!(unreadable_queue);
        }
    }
    row
}

/// Why a fresh observation, taken just before the stamp
/// transaction, won't let that transaction run.
///
/// The queue scan can't see work typed at the pane, and the pass
/// classified this lane minutes of other checks ago, so a stamp
/// judged on the classification alone moves the span of a lane
/// somebody has since given work by hand. The caller therefore
/// reads the lane again — status, screen or event log, transcript
/// and held input — with no lock held, since Herdr I/O under the
/// global lock set would hold every writer behind a pane read.
/// Only then does the transaction take its locks and rejudge the
/// record and the queue under them.
///
/// What remains is the window between that read and the stamp
/// write, since none of the transaction's locks excludes somebody
/// typing at the terminal. Ordinarily it's the filesystem
/// judgement and one round of nonblocking tries; where a busy
/// lifecycle or delivery lock sends the rounds around again, the
/// two-minute bound governs those rounds rather than the elapsed
/// window, because the last judgement, the queue scan, and the
/// writes sit outside it. Work typed inside that window still
/// leaves no document, so the stamp can land on it. A later pass
/// clears it once that pass proves the newer turn, which work
/// still running and a screen-only turn that finished between
/// passes may not do at once, and clearing brings no span back.
/// Reading the pane under the locks would only shrink the window;
/// closing it whole would need terminal input excluded across
/// the stamp.
///
/// A turn a digest explains doesn't refuse anything, by the same
/// accounting the clearing uses, and neither does work the queue
/// can name: that work goes to the transaction, which cancels the
/// stamp by name under its locks rather than this read guessing
/// at a queue that may move before they stand.
fn reobservation_refusal(
    probe: &dyn Probe,
    fresh: &Observation,
    stamp: &Finished,
    token: &str,
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<(&'static str, String)> {
    if fresh.record_token.as_deref() != Some(token) {
        return Some((
            "changed",
            "the lane was replaced between classification and the stamp, so the \
             re-observation describes a successor"
                .to_owned(),
        ));
    }
    if stamp.kind == "dead" {
        return (fresh.status != "gone").then(|| {
            (
                "changed",
                format!(
                    "the harness answered as {:?} when the pass looked again just before \
                     the stamp, so it wasn't gone after all",
                    fresh.status
                ),
            )
        });
    }
    if fresh.status == "gone" {
        // Gone is only an unknown status beside a probe error, so
        // it holds two lanes at once. A backend that positively
        // named the pane missing (or a wrapper proved not running)
        // proved the harness gone after its verdict, and the
        // finish is still true: its reports still need to move
        // rather than waiting for a dead episode to come due. A
        // transient failure — a timeout, a terminal server that
        // went down between classification and the stamp, a session
        // scan that found no match — read nothing at all, so work
        // typed at the pane in that window would stamp unseen. That
        // lane waits for a pass that can read it. A dead stamp
        // keeps the wider reading above: its episode already proved
        // the absence sustained past its window.
        return (!fresh.proved_gone).then(|| {
            (
                "unjudged",
                "the lane couldn't be read again just before the stamp, and the probe \
                 error didn't prove it gone, so nothing proves the verdict still \
                 stands; the next pass judges it afresh"
                    .to_owned(),
            )
        });
    }
    let unreadable = (fresh.screen.is_none() && fresh.headless.is_none())
        || fresh
            .headless
            .as_ref()
            .is_some_and(|view| view.unreadable.is_some())
        || fresh
            .screen
            .as_deref()
            .is_some_and(|screen| scrolled_below(screen).is_some());
    if unreadable {
        return Some((
            "unjudged",
            "the lane couldn't be read again just before the stamp, so nothing proves \
             the verdict still stands; the next pass judges it afresh"
                .to_owned(),
        ));
    }
    let anchor = stamp.turn_end.unwrap_or(stamp.since);
    let verdict_now = match (&fresh.headless, &fresh.screen) {
        (Some(view), _) => crate::headless::watch::verdict(view, &options.markers),
        (None, Some(screen)) => verdict_line(screen, &options.markers),
        (None, None) => None,
    };
    let same_verdict = match (&stamp.verdict, &verdict_now) {
        (Some(stamped), Some(now)) => same_verdict(stamped, now),
        _ => false,
    };
    let new_turn = !matches!(fresh.status.as_str(), "idle" | "done")
        || fresh.headless.as_ref().is_some_and(|view| {
            view.busy_since.is_some()
                || view
                    .turn_completed_at
                    .is_some_and(|at| at > anchor + CLOCK_SLACK_SECONDS)
        })
        || turns_since_stamp(fresh, stamp).is_some_and(|turns| !turns.is_empty())
        || !same_verdict;
    if !new_turn {
        return None;
    }
    // Work in a phase no tombstone can recall belongs to the
    // transaction, which reads it again under the delivery lock
    // and cancels by name. No pending prompt earns that deferral
    // beside a typed turn, a stranded paste included however
    // plainly its typing crossed the barrier: its sender can
    // cancel it without any lock, the transaction would then set
    // it aside rather than cancel by name, and the stamp would land
    // on the typed work it never saw. The stranded paste still
    // stops the stamp below, since crossed work is exactly what
    // digest accounting refuses to explain away.
    if let Some(scan) = scan_queue(probe, &fresh.name, now, anchor) {
        let named = scan
            .items
            .iter()
            .any(|item| item.work && item.phase == QueuePhase::Inflight)
            || !scan
                .work_after(anchor, &[QueuePhase::Processed, QueuePhase::Failed])
                .is_empty();
        if named {
            return None;
        }
    }
    if notices_only_since(probe, fresh, stamp, now) {
        return None;
    }
    Some((
        "changed",
        "the lane took a turn no queue document explains between classification and \
         the stamp, so work typed at the pane superseded the verdict; the next pass \
         judges whatever it finishes next"
            .to_owned(),
    ))
}

/// Stamp every finish this pass proved and clear every stamp it
/// proved stale, returning the report rows. `--check-only` stamps
/// nothing and clears nothing. A probe without a registry answers
/// `None` for both writes, which keeps episode fixtures working
/// without pretending a stamp landed.
///
/// Record standing and the designation exempt a lane here, and the
/// transaction rechecks both under its locks for the pass that raced
/// a change. Only record standing counts: `--standing NAME` shapes
/// this watcher's notices, and a tree reader has never heard of it.
pub(super) fn stamp_and_clear(
    probe: &mut dyn Probe,
    proofs: &[PassProof],
    observations: &[&Observation],
    facts: Option<&ControlFacts>,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<Value> {
    if options.check_only {
        return Vec::new();
    }
    // Asked once, before any stamp: a pass that couldn't tell a
    // down terminal server from a dead team stamps no death at all,
    // while its verdicts (read from panes and logs it did reach)
    // still stand.
    let terminal_unjudged = probe.terminal_server_unjudged();
    let mut rows = Vec::new();
    for proof in proofs {
        let Some(observation) = observations.iter().find(|row| row.name == proof.agent) else {
            continue;
        };
        let node = facts.and_then(|facts| facts.node(&proof.agent));
        if let Some(stamp) = proposed_stamp(proof, options) {
            if proof.kind == Some(EpisodeKind::Dead) && terminal_unjudged {
                if facts.is_some() {
                    rows.push(json!({
                        "agent": proof.agent,
                        "kind": stamp.kind,
                        "since": stamp.since,
                        "outcome": "unjudged",
                        "reason": "every ordinary lane this pass checked was gone and the \
                                   budget cut one it didn't, so a down terminal server \
                                   can't be told from a dead team",
                    }));
                }
                continue;
            }
            // An echoed marker isn't a finish. The episode and its
            // notice already stand; the stamp and the span rewrite
            // wait for a verdict read through a reply row, or a
            // headless event log.
            if proof.kind == Some(EpisodeKind::ChildDone) && !proof.verdict_proof {
                if facts.is_some() {
                    rows.push(json!({
                        "agent": proof.agent,
                        "kind": stamp.kind,
                        "since": stamp.since,
                        "outcome": "unproved",
                        "reason": "a marker no reply row vouches for isn't proof enough to stamp \
                                   a finish and rewrite its span",
                    }));
                }
                continue;
            }
            // No token captured at check time means no generation to
            // bind the stamp to, and a node missing from the control
            // view mustn't quietly become that absence. The view is
            // built after the checks, so a node under this name can
            // already be a successor; its token decides whether the
            // shortcuts below describe the lane the pass proved at
            // all. When they don't, nothing here exempts or spares
            // the stamp by the successor's standing, designation,
            // stamp, or span. The mismatch itself stays the
            // transaction's to refuse under its locks, so the
            // captured token goes through exactly as read.
            let Some(token) = proof.token.as_deref() else {
                if facts.is_some() {
                    rows.push(json!({
                        "agent": proof.agent,
                        "kind": stamp.kind,
                        "since": stamp.since,
                        "outcome": "no-token",
                        "reason": "the status row this pass checked named no record token, \
                                   so no generation can be stamped",
                    }));
                }
                continue;
            };
            let replaced = node.is_some_and(|node| node.token != token);
            let node = node.filter(|node| node.token == token);
            let standing = !replaced
                && (node.is_some_and(|node| node.standing)
                    || (node.is_none() && observation.standing));
            let designated = !replaced
                && facts
                    .and_then(|facts| facts.designated.as_deref())
                    .is_some_and(|designated| designated == proof.agent);
            if standing || designated {
                rows.push(json!({
                    "agent": proof.agent,
                    "kind": stamp.kind,
                    "since": stamp.since,
                    "outcome": "exempt",
                    "reason": if designated {
                        "designated coordinator"
                    } else {
                        "record standing"
                    },
                }));
                continue;
            }
            // A same-stamp repeat still runs when a report records
            // this lane, because a crash between the stamp and the
            // rewrites leaves exactly that behind and only the
            // transaction converges it.
            // Parked reports count here too, by their remembered
            // edge as well as by a stray recorded one an older or
            // hand-edited record may carry. Only the transaction
            // converges either.
            let stranded = !replaced
                && facts.is_some_and(|facts| {
                    facts.nodes.iter().any(|other| {
                        other.name != proof.agent
                            && (other.recorded_manager.as_deref() == Some(proof.agent.as_str())
                                || other.parked_manager.as_deref() == Some(proof.agent.as_str()))
                    })
                });
            if !stranded
                && node
                    .and_then(|node| node.finished.as_ref())
                    .is_some_and(|existing| same_finished_stamp(existing, &stamp))
            {
                rows.push(json!({
                    "agent": proof.agent,
                    "kind": stamp.kind,
                    "since": stamp.since,
                    "outcome": "already-stamped",
                }));
                continue;
            }
            // Look again, per lane and just before its transaction,
            // with no lock held. A probe that can't re-observe
            // answers `None` and the pass observation stands, which
            // is what episode fixtures do; the production probe
            // always answers, and a failed read defers the stamp
            // rather than stamping on the classification alone.
            let fresh = match probe.reobserve(&proof.agent) {
                Some(Ok(fresh)) => {
                    if let Some((outcome, reason)) =
                        reobservation_refusal(probe, &fresh, &stamp, token, now, options)
                    {
                        rows.push(json!({
                            "agent": proof.agent,
                            "kind": stamp.kind,
                            "since": stamp.since,
                            "outcome": outcome,
                            "reason": reason,
                        }));
                        continue;
                    }
                    Some(fresh)
                }
                Some(Err(error)) => {
                    rows.push(json!({
                        "agent": proof.agent,
                        "kind": stamp.kind,
                        "since": stamp.since,
                        "outcome": "unjudged",
                        "reason": format!(
                            "the lane couldn't be read again just before the stamp ({error}), so nothing proves the finish still stands"
                        ),
                    }));
                    continue;
                }
                None => None,
            };
            // Input the harness holds isn't a queue document and
            // carries no send kind, so the transaction needs a count
            // to judge it: the fresh read's, where one stands, since
            // input queued at the pane during the pass is exactly
            // what the classification couldn't see. A headless lane
            // holds its input in the queue the transaction reads.
            let (queued_inputs, _) = held_inputs(fresh.as_ref().unwrap_or(observation));
            match probe.stamp_finished(
                &proof.agent,
                &StampRequest(stamp.clone()),
                queued_inputs,
                Some(token),
                now,
            ) {
                Some(Ok(StampOutcome(outcome))) => {
                    rows.push(transaction_row(&proof.agent, &stamp, outcome))
                }
                Some(Err(error)) => rows.push(json!({
                    "agent": proof.agent,
                    "kind": stamp.kind,
                    "since": stamp.since,
                    "outcome": "error",
                    "error": error.to_string(),
                })),
                None => {}
            }
            continue;
        }
        // Clearing judges one generation's stamp with that same
        // generation's proof. A successor under the name keeps its
        // stamp unjudged here, rather than collecting a kept row
        // from its predecessor's turn; the clear itself rechecks
        // the token under its locks for a replacement after this.
        let Some(token) = proof.token.as_deref() else {
            continue;
        };
        let Some(node) = node.filter(|node| node.token == token) else {
            continue;
        };
        let Some(existing) = &node.finished else {
            continue;
        };
        if !proof_clears(existing, proof) {
            continue;
        }
        if notices_only_since(probe, observation, existing, now) {
            rows.push(json!({
                "agent": proof.agent,
                "kind": existing.kind,
                "since": existing.since,
                "outcome": "kept",
                "reason": "everything the queue delivered since the stamped turn was a \
                           notice or other input that isn't work, and no turn since \
                           needs another explanation",
            }));
            continue;
        }
        // Clearing brings no old span back. The reports were rewritten
        // when the lane finished, so there's nothing to restore here.
        match probe.clear_finished(&proof.agent, Some(token)) {
            Some(Ok(true)) => rows.push(json!({
                "agent": proof.agent,
                "kind": existing.kind,
                "since": existing.since,
                "outcome": "cleared",
                "reason": if proof.status == "working" {
                    "consecutive passes proved it working on a turn that isn't the stamped one"
                } else {
                    "the pass proved it idle on a newer turn"
                },
            })),
            Some(Ok(false)) => {}
            Some(Err(error)) => rows.push(json!({
                "agent": proof.agent,
                "kind": existing.kind,
                "since": existing.since,
                "outcome": "error",
                "error": error.to_string(),
            })),
            None => {}
        }
    }
    rows
}

/// The recipient a notice actually goes to, given where the role walk
/// landed. An explicit `--coordinator` overrides the sink alone: a
/// walk that lands on the designated coordinator goes to the
/// configured one instead, while every manager the walk chose keeps
/// its notice. `None` names the configured coordinator, as batches
/// have always spelled it.
pub(super) fn sink_recipient(
    walked: Option<&str>,
    designated: Option<&str>,
    configured: &str,
) -> Option<String> {
    walked
        .filter(|recipient| *recipient != configured && Some(*recipient) != designated)
        .map(str::to_owned)
}

/// How the designation and the configured sink disagreed this pass,
/// when they did, so a stale `--coordinator` doesn't quietly become
/// the tree.
pub(super) fn designation_row(facts: &ControlFacts, options: &WatchAgentsOptions) -> Value {
    match &facts.designated {
        Some(designated) if *designated != options.coordinator => json!({
            "designated": designated,
            "configured_coordinator": options.coordinator,
            "disagreement": format!(
                "the registry designates {designated}, and this watcher was configured with {}; \
                 the role walk judges the tree, and only the notices it sinks to the designated \
                 coordinator go to the configured one",
                options.coordinator,
            ),
        }),
        Some(designated) => json!({"designated": designated}),
        None => json!({"designated": Value::Null}),
    }
}

/// Point every observation at the recipient `facts` routes it to.
/// The pass calls this after stamping, from the rebuilt view, and
/// `recipient_for` then skips managers who can't read a notice now.
pub(super) fn apply_recipients(
    observations: &mut [Observation],
    facts: &ControlFacts,
    options: &WatchAgentsOptions,
) {
    for observation in observations {
        if let Some(node) = facts.node(&observation.name) {
            observation.recipient = sink_recipient(
                node.recipient.as_deref(),
                facts.designated.as_deref(),
                &options.coordinator,
            );
        }
    }
}

/// Whether a notice's parked hold hasn't passed. A held notice stays
/// out of a batch intent, out of the rate-limit arithmetic and out of
/// a tier-0 digest, rather than merely arriving late in one.
pub(super) fn notice_held(notice: &PendingNotice, now: f64) -> bool {
    notice.not_before.is_some_and(|at| now < at)
}

/// Whether a parked lane's notice waits for the review. Idle
/// escalations wait with the rest, the red alert included, since
/// parking is an explicit decision that this lane may sit. A blocked
/// prompt, a `BLOCKED:` verdict and a dead harness never wait:
/// parking quiets bookkeeping, never alarms.
fn waits_for_review(notice: &PendingNotice, options: &WatchAgentsOptions) -> bool {
    !notice.kind.is_blocked()
        && notice.kind != EpisodeKind::Dead
        && !(notice.kind == EpisodeKind::ChildDone && blocked_verdict(&notice.detail, options))
}

/// Refresh the hold on every unbatched notice from this pass's
/// control view, beside the recipient the pass re-decides. An unpark
/// releases the notice in the next pass, a re-park extends the hold,
/// and an episode that ended before the review has already withdrawn
/// its notice by the ordinary rule. Once the review passes, the
/// notices still current go out marked as that lane's parked review.
///
/// A notice already in a batch keeps that batch's identity, for the
/// same reason its recipient isn't re-decided: the copy may already
/// stand in a queue under the batch's ID.
pub(super) fn refresh_parked_holds(
    state: &mut WatchState,
    facts: Option<&ControlFacts>,
    in_flight: &[String],
    now: f64,
    options: &WatchAgentsOptions,
) {
    let Some(facts) = facts else { return };
    for notice in &mut state.pending {
        if in_flight.contains(&notice.key()) {
            continue;
        }
        // A lane the view can't read keeps the hold it had. Clearing
        // it would release a notice on no evidence, and the lane's own
        // episode settles the question soon enough.
        let Some(node) = facts.node(&notice.agent) else {
            continue;
        };
        match node.parked_review_at {
            Some(review_at) if waits_for_review(notice, options) => {
                notice.not_before = Some(review_at);
                notice.parked_review = now >= review_at;
            }
            _ => {
                notice.not_before = None;
                notice.parked_review = false;
            }
        }
    }
}

/// Recorded reports still pointing at a finished, stopping or absent
/// agent, which means an older build, a failed transaction or a hand
/// edit. The derivation already refuses to nest anything under them,
/// so this is the checker naming what's left rather than the
/// mechanism. Each row prints its remedy, because a checker that
/// only complains is how a stale tree stays stale.
pub(super) fn recorded_report_findings(facts: &ControlFacts) -> Vec<Value> {
    let remedy = |report: &str| match &facts.designated {
        Some(designated) => format!(
            "agentctl manage {report} --by {designated}, or name a manager holding a current \
             grant (`agentctl org audit` lists the rest)"
        ),
        None => format!(
            "agentctl manage {report} --by MANAGER, with a manager holding a current grant \
             (`agentctl org audit` lists the rest)"
        ),
    };
    let mut findings = Vec::new();
    for node in &facts.nodes {
        if let Some(manager) = &node.recorded_manager {
            let Some(manager_node) = facts.node(manager) else {
                continue;
            };
            let stamped = manager_node.finished.is_some()
                && !manager_node.standing
                && facts.designated.as_deref() != Some(manager.as_str());
            let state = if manager_node.lifecycle == "stopping" {
                "stopping"
            } else if stamped
                || matches!(manager_node.lifecycle.as_str(), "stopped" | "launch_failed")
            {
                "finished"
            } else {
                continue;
            };
            findings.push(json!({
                "agent": node.name,
                "recorded_manager": manager,
                "manager_state": state,
                "lifecycle": manager_node.lifecycle,
                "finished_kind": manager_node.finished.as_ref().map(|stamp| stamp.kind.clone()),
                "departing": manager_node.departing,
                "finding": format!(
                    "{} is still recorded under {manager}, who is {state} and holds no reports",
                    node.name,
                ),
                "remedy": remedy(&node.name),
            }));
        } else if let Some(absent) = &node.recorded_manager_absent {
            findings.push(json!({
                "agent": node.name,
                "recorded_manager": absent,
                // One readable registry can't tell an archived manager
                // from a removed or unreadable one, and saying so is
                // cheaper than a confident wrong state.
                "manager_state": "archived-or-absent",
                "finding": format!(
                    "{} is still recorded under {absent}, and no live record answers to that \
                     edge's token",
                    node.name,
                ),
                "remedy": remedy(&node.name),
            }));
        }
    }
    findings
}
