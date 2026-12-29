//! Tests written for the section-13 traceability pass: the cases of the design's proof plan that
//! no earlier test named or proved. Each test carries the design's own name, so the table in
//! `ai_docs/plans/2026-12-28-remote-lane-placement-section13-trace.md` finds it verbatim.

use super::super::census::{Attribution, ChannelHolds, ReconSource};
use super::super::channel::{
    ChannelConfig, ColdHome, Destination, ExportReceipt, ExportRequest, OutputsChannel,
    ReceiptStatus, UNDECLARED,
};
use super::super::export::{check_receipt, operation_id, AttemptAnswer, ClosedAs};
use super::super::fakehost::GitState;
use super::super::nodefiles::{Declaration, DECLARATION, LEASE};
use super::super::reaper::Blocked;
use super::super::types::Refusal;
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const CHECKOUT: &str = "/work/checkout";

/// Run the node to just before expiry, so the next fire is the first teardown fire.
fn to_teardown(lab: &mut Lab) {
    let effective = lab.lease().effective;
    let now = lab.p.backend.node_clock.now();
    lab.advance(effective - now - 1);
}

fn refusal_of(result: Result<Established, Refusal>) -> (Step, Reason) {
    let refusal = result.expect_err("the establish must refuse");
    (refusal.step, refusal.reason)
}

fn with_evidence(request: &mut PlacementRequest) {
    request.outputs.push(DeclaredOutput {
        output_id: "evidence".to_owned(),
        path: "outputs/result.txt".to_owned(),
        kind: OutputKind::LargeEvidence,
    });
}

fn dirty(lab: &Lab, unpushed: u32) {
    lab.host().set_git(
        CHECKOUT,
        &GitState {
            head: "head-1".to_owned(),
            upstream: "origin/main".to_owned(),
            unpushed,
            ..GitState::default()
        },
    );
}

fn actions_of_last_tick(lab: &Lab) -> Vec<Action> {
    lab.p
        .backend
        .reports
        .last()
        .map(|(_, report)| report.actions.clone())
        .unwrap_or_default()
}

fn all_actions(lab: &Lab) -> Vec<Action> {
    lab.p
        .backend
        .reports
        .iter()
        .flat_map(|(_, report)| report.actions.clone())
        .collect()
}

fn answers(lab: &Lab) -> Vec<AttemptAnswer> {
    lab.node()
        .sections
        .export
        .attempts
        .iter()
        .map(|attempt| attempt.answer)
        .collect()
}

// ---- preflight over the capabilities ----

#[test]
fn preflight_refuses_a_channel_without_the_listing() {
    let mut lab = Lab::new();
    lab.p.backend.caps.outputs_listing = false;
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::OutputsListingMissing)
    );
    assert!(lab.p.backend.log.is_empty(), "no verb ran");
}

#[test]
fn preflight_refuses_a_destination_on_the_node() {
    let mut lab = Lab::new();
    lab.p.backend.caps.outputs_destination_off_node = false;
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::OutputsDestinationOnNode)
    );
    assert!(lab.p.backend.log.is_empty(), "no verb ran");
}

#[test]
fn preflight_refuses_without_a_journal_harvest() {
    let mut lab = Lab::new();
    lab.p.backend.caps.journal_harvest = false;
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::Preflight, Reason::JournalHarvestMissing)
    );
    assert!(lab.p.backend.log.is_empty(), "no verb ran");
}

// ---- the horizon ----

/// Refuse every window until the node clock is within `lead` of the horizon, with the calls
/// taking no time.
fn refuse_until_before_horizon(lab: &mut Lab, lead: Secs) -> Secs {
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    let horizon = lab.lease().horizon();
    let now = lab.p.backend.node_clock.now();
    lab.advance(horizon - lead - now);
    horizon
}

#[test]
fn a_call_that_crosses_h_follows_the_answer_table() {
    let policy = PlacementPolicy::proposal();
    // An answer of exported that arrives after H is an exported answer: no stranded label.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let horizon = refuse_until_before_horizon(&mut lab, 100);
    lab.p.backend.channel.refuse_all = None;
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export - 100;
    lab.advance(2 * policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    let window_start = node.sections.export.attempts.last().unwrap().window_start;
    assert!(window_start < horizon, "the window began before H");
    assert!(
        lab.p.backend.node_clock.now() >= horizon,
        "and the call ended after it"
    );
    assert!(
        !all_actions(&lab).contains(&Action::Stranded),
        "an exported answer is never labelled stranded"
    );
    assert_eq!(node.sections.teardown_disk, DiskState::DeletedVerified);
    // That call's own answer is what the row holds: exported, every declared output receipted
    // by the attempt that crossed H, nothing remaining, a rescue and the undeclared sentence.
    let crossing = node.sections.export.attempts.last().unwrap();
    assert_eq!(crossing.answer, AttemptAnswer::Exported);
    let row = lab.row();
    // The lane is clean, so its rescue is the proof of an empty one and has no receipt.
    let declared: BTreeSet<&str> = row
        .declared_outputs
        .iter()
        .filter(|output| output.kind != OutputKind::RescueBundle)
        .map(|output| output.output_id.as_str())
        .collect();
    let receipted: BTreeSet<&str> = node
        .sections
        .export
        .receipts
        .iter()
        .filter(|receipt| receipt.operation_id == crossing.operation_id)
        .map(|receipt| receipt.output_id.as_str())
        .collect();
    assert_eq!(receipted, declared, "every output, by the crossing attempt");
    assert!(node.sections.export.remaining.is_empty());
    assert_eq!(node.sections.export.rescue, Some(RescueState::Empty));
    assert_eq!(node.sections.export.undeclared.as_deref(), Some(UNDECLARED));

    // A refused answer that arrives after H leaves the label to step (6), which sets it after
    // the answer was recorded, in the same tick.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 1); // a bundle to refuse as well, so nothing at all is accepted
    let horizon = refuse_until_before_horizon(&mut lab, 100);
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export - 100;
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Stranded);
    assert!(lab.p.backend.node_clock.now() >= horizon);
    // The crossing call's own answer was a refusal, and its entries are what the row lists.
    let crossing = export.attempts.last().unwrap();
    assert_eq!(crossing.answer, AttemptAnswer::Refused);
    assert!(
        crossing.window_start < horizon,
        "the window that was refused began before H, and its call ended after it"
    );
    assert!(export.receipts.is_empty(), "a refusal receipts nothing");
    assert!(
        !export.remaining.is_empty() && export.remaining.iter().all(|r| r.name == "down"),
        "{:?}",
        export.remaining
    );
    let ticks: Vec<Vec<Action>> = lab
        .p
        .backend
        .reports
        .iter()
        .map(|(_, report)| report.actions.clone())
        .filter(|actions| actions.contains(&Action::Stranded))
        .collect();
    assert_eq!(ticks.len(), 1, "stranded is set once");
    let order = |needle: &dyn Fn(&Action) -> bool| ticks[0].iter().position(needle).unwrap();
    assert!(
        order(&|a| matches!(a, Action::ExportAttempt(_))) < order(&|a| *a == Action::Stranded),
        "the answer is recorded, then the label"
    );

    // A partial answer that arrives after H: what landed is receipted by that call, what did not
    // is listed, the label follows in the same tick, and nothing is deleted.
    let mut lab = Lab::new();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.lane_works();
    let horizon = refuse_until_before_horizon(&mut lab, 100);
    lab.p.backend.channel.refuse_all = None;
    lab.p.backend.channel.stop_after = Some(1);
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export - 100;
    lab.advance(2 * policy.poll_interval);
    let node = lab.node();
    assert!(lab.p.backend.node_clock.now() >= horizon);
    let crossing = node.sections.export.attempts.last().unwrap();
    assert_eq!(crossing.answer, AttemptAnswer::Partial);
    assert!(
        crossing.window_start < horizon,
        "the window that came back partial began before H, and its call ended after it"
    );
    assert_eq!(node.sections.export.state, ExportState::Stranded);
    assert_eq!(node.sections.export.receipts.len(), 1);
    assert_eq!(
        node.sections.export.receipts[0].operation_id,
        crossing.operation_id
    );
    assert!(node
        .sections
        .export
        .remaining
        .iter()
        .any(|r| r.name == "channel-stopped"));
    assert_ne!(node.sections.teardown_disk, DiskState::DeletedVerified);
    assert!(lab.lane_bytes() > 0, "stranded outputs are not deleted");
}

#[test]
fn a_fire_between_stranded_windows_still_writes_the_row_and_sets_stranded_at_h() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let horizon = refuse_until_before_horizon(&mut lab, 1);
    let before = lab.node().sections.observation.node_revision;
    let fires_before = lab.p.backend.reports.len();
    assert_ne!(lab.node().sections.export.state, ExportState::Stranded);
    // Every fire up to one second before H has run, so the next fire is the first at or after H:
    // it opens no window (the last began under stranded_retry ago) and still sets the label,
    // which is a write. Step one second at a time to that fire and no further.
    let mut steps = 0;
    while lab.p.backend.reports.len() == fires_before {
        lab.advance(1);
        steps += 1;
        assert!(steps <= 2 * policy.poll_interval, "no fire came");
    }
    assert_eq!(
        lab.p.backend.reports.len(),
        fires_before + 1,
        "exactly one fire"
    );
    let actions = actions_of_last_tick(&lab);
    assert!(
        actions.contains(&Action::Stranded),
        "the first fire at or after H set the label: {actions:?}"
    );
    assert!(lab.p.backend.node_clock.now() >= horizon);
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::AttemptOpened(_))),
        "no window was due on that fire: {actions:?}"
    );
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Stranded);
    assert!(
        node.sections.observation.node_revision > before,
        "the label was written"
    );
    // Further fires inside stranded_retry open no window and change nothing about the label.
    let calls = lab.p.backend.channel.calls;
    lab.advance(3 * policy.poll_interval);
    assert_eq!(lab.p.backend.channel.calls, calls);
    assert_eq!(lab.node().sections.export.state, ExportState::Stranded);
}

// ---- windows, continuations and crashes ----

#[test]
fn a_continuation_is_allowed_by_the_spent_w2_and_checked_just_before_its_w1b_on_the_at_it_writes() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    lab.p.backend.channel.export_takes = 40;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    let first = &export.attempts[0];
    let second = &export.attempts[1];
    assert_eq!(first.answer, AttemptAnswer::SpentReceipt);
    assert_eq!(second.answer, AttemptAnswer::Exported);
    assert_eq!(
        first.window_start, second.window_start,
        "one window, one t0"
    );
    assert_eq!(first.quiesced_at, second.quiesced_at, "no second quiesce");
    assert_eq!(first.captured_at, second.captured_at, "no second capture");
    assert_eq!(
        second.at.unwrap(),
        first.at.unwrap() + 40,
        "the continuation's `at` is a fresh reading, taken when it was checked"
    );
    // And it is the reading the call carried: each attempt recorded the `at` of the request the
    // door received for it, with the deadline of its own window.
    let requests = &lab.p.backend.channel.requests;
    assert_eq!(requests.len(), 2);
    for (attempt, (request, _)) in export.attempts.iter().zip(requests) {
        assert_eq!(attempt.operation_id, request.op);
        assert_eq!(attempt.at, Some(request.at), "{}", attempt.operation_id);
        assert_eq!(attempt.deadline, request.deadline());
    }
    assert_ne!(requests[0].0.at, requests[1].0.at);
}

#[test]
fn a_continuation_that_fails_its_checks_closes_the_window_in_w2w_with_no_attempt() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    // The spent answer comes back with less than min_export_window left: no continuation.
    lab.p.backend.channel.export_takes =
        policy.quiesce + policy.export - policy.min_export_window + 1;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    let window = export.window.clone().expect("a window");
    assert_eq!(
        export.attempts.len(),
        1,
        "no attempt exists for the refused continuation"
    );
    assert_eq!(export.attempts[0].answer, AttemptAnswer::SpentReceipt);
    assert_eq!(
        window.closed_as,
        Some(ClosedAs::Spent),
        "W2w closed it spent"
    );
    assert_eq!(window.calls, 1);
    assert_eq!(
        lab.p.backend.channel.calls, 1,
        "the continuation was never sent"
    );
    assert_eq!(export.n, 1);
    assert_eq!(
        export.asks.spent.windows, 1,
        "the window W2w closed spent counts once"
    );
    assert_eq!(export.asks.refusal.count, 0);
}

#[test]
fn a_crash_between_a_spent_w2_and_its_continuation_leaves_a_window_w0_closes() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    to_teardown(&mut lab);
    // W1, W1b and W2 land; the continuation's W1b does not.
    lab.p.backend.faults.store_writes_before_failure = Some(3);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(answers(&lab), vec![AttemptAnswer::SpentReceipt]);
    assert_eq!(
        export.window.as_ref().unwrap().closed_as,
        None,
        "the window is open: a spent answer may continue"
    );
    // The next fire's W0 closes it, and the next window opens under a new number.
    lab.p.backend.faults.store_writes_before_failure = Some(1);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        export.window.as_ref().unwrap().closed_as,
        Some(ClosedAs::Spent)
    );
    assert_eq!(export.n, 1, "the next window's own write did not land");
    assert_eq!(
        export.asks.spent.windows, 1,
        "W0 closed the window spent and counted it, once"
    );
    lab.advance(3 * lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert!(export.n >= 2, "a fresh number: {}", export.n);
    assert_eq!(
        export.asks.spent.windows, 0,
        "the window that exported reset it"
    );
}

#[test]
fn w0_never_rewrites_a_durable_spent_answer_and_closes_the_window_spent() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    to_teardown(&mut lab);
    lab.p.backend.faults.store_writes_before_failure = Some(3);
    lab.advance(lab.policy().poll_interval);
    let before = lab.node().sections.export.attempts[0].clone();
    assert_eq!(before.answer, AttemptAnswer::SpentReceipt);
    lab.p.backend.faults.store_writes_before_failure = Some(1); // W0 only
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        export.attempts[0], before,
        "the durable answer is untouched, reason included"
    );
    assert_eq!(export.window.unwrap().closed_as, Some(ClosedAs::Spent));
    assert_eq!(
        export.asks.spent.windows, 1,
        "a window that closed spent counts once"
    );
}

#[test]
fn window_calls_starts_at_zero_and_counts_each_w1b() {
    let calls_after = |writes: usize, spent: u32| {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        lab.p.backend.channel.force_spent = spent;
        to_teardown(&mut lab);
        lab.p.backend.faults.store_writes_before_failure = Some(writes);
        lab.advance(lab.policy().poll_interval);
        lab.node().sections.export.window.unwrap().calls
    };
    assert_eq!(calls_after(1, 0), 0, "W1 opened the window: no call yet");
    assert_eq!(calls_after(2, 0), 1, "W1b counts the first call");
    assert_eq!(
        calls_after(4, 1),
        2,
        "and the continuation's W1b the second"
    );
}

#[test]
fn a_leftover_in_flight_becomes_in_doubt_at_w0_and_the_call_scope_is_killed() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    lab.p.backend.faults.store_writes_before_failure = Some(2); // W1 and W1b, then the disk fails
    lab.advance(lab.policy().poll_interval);
    assert_eq!(answers(&lab), vec![AttemptAnswer::InFlight]);
    assert_eq!(lab.host().scope_kills(), 0);
    lab.p.backend.faults.store_writes_before_failure = Some(1); // W0 only
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "reaper-died"
    );
    assert!(
        lab.host().scope_kills() >= 1,
        "whatever the dead reaper started is killed"
    );
    assert_eq!(export.window.unwrap().closed_as, Some(ClosedAs::InDoubt));
}

#[test]
fn covers_is_set_only_by_w0_and_w2_and_a_crash_between_w2_and_the_harvest_leaves_acked_below_covers(
) {
    // W1 and W1b move nothing.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    lab.p.backend.faults.store_writes_before_failure = Some(2);
    lab.advance(lab.policy().poll_interval);
    assert_eq!(lab.node().sections.export.harvest.covers, None);
    // W0 sets it, to the revision it writes.
    lab.p.backend.faults.store_writes_before_failure = Some(1);
    lab.advance(lab.policy().poll_interval);
    let node = lab.node();
    assert_eq!(
        node.sections.export.harvest.covers,
        Some(node.sections.observation.node_revision),
        "W0's own revision"
    );
    // W2 sets it. A crash anywhere after W2 and before the harvest's own record leaves `acked`
    // below `covers`; some such budgets let the put land and lose only its acknowledgement, and
    // the next fire converges on that same copy without writing another.
    let mut landed_unacked = 0;
    let mut never_put = 0;
    for writes in 3..9 {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        to_teardown(&mut lab);
        lab.p.backend.faults.store_writes_before_failure = Some(writes);
        lab.advance(lab.policy().poll_interval);
        let export = lab.node().sections.export;
        let Some(covers) = export.harvest.covers else {
            continue;
        };
        if export.harvest.acked.is_some_and(|acked| acked >= covers) {
            continue;
        }
        if lab.p.backend.journal.puts() == 1 {
            landed_unacked += 1;
        } else {
            never_put += 1;
        }
        lab.advance(lab.policy().poll_interval);
        let export = lab.node().sections.export;
        assert_eq!(
            export.harvest.acked,
            Some(covers),
            "writes {writes}: the next fire harvests"
        );
        assert_eq!(
            lab.p.backend.journal.puts(),
            1,
            "writes {writes}: one copy for one covers"
        );
    }
    assert!(
        landed_unacked >= 1,
        "a crash after the put and before its record"
    );
    assert!(never_put >= 1, "a crash before the put");

    // W2 sets it to the revision it writes, and nothing after it moves it: not the delete and
    // verify that follow in the same tick, not the step-6 row, and not W2w, which closes a window
    // without an attempt.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    let before = lab.node().sections.observation.node_revision;
    lab.advance(lab.policy().poll_interval);
    let node = lab.node();
    let covers = node.sections.export.harvest.covers.expect("W2 set it");
    assert!(covers > before, "a revision of this tick");
    assert!(
        covers < node.sections.observation.node_revision,
        "the writes after W2 (delete, verify, harvest, step 6) did not move it"
    );
    assert_eq!(node.sections.export.harvest.acked, Some(covers));
    let policy = lab.policy();
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    lab.p.backend.channel.export_takes =
        policy.quiesce + policy.export - policy.min_export_window + 1;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let node = lab.node();
    assert_eq!(
        node.sections.export.window.as_ref().unwrap().closed_as,
        Some(ClosedAs::Spent),
        "W2w closed the window"
    );
    assert_eq!(
        node.sections.export.attempts.len(),
        1,
        "with no attempt of its own"
    );
    let covers = node.sections.export.harvest.covers.expect("W2 set it");
    assert!(
        covers < node.sections.observation.node_revision,
        "W2w wrote a later revision and did not carry `covers` to it"
    );
    assert_eq!(node.sections.export.harvest.acked, Some(covers));
    // The same tick stopped after W2 (three writes: W1, W1b, W2) and after W2w (a fourth): the
    // window is open in one and closed in the other, and `covers` is the same revision in both.
    let after_writes = |writes: usize| {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        lab.p.backend.channel.force_spent = 1;
        lab.p.backend.channel.export_takes =
            policy.quiesce + policy.export - policy.min_export_window + 1;
        to_teardown(&mut lab);
        lab.p.backend.faults.store_writes_before_failure = Some(writes);
        lab.advance(policy.poll_interval);
        let node = lab.node();
        (
            node.sections.export.harvest.covers,
            node.sections.export.window.and_then(|w| w.closed_as),
            node.sections.observation.node_revision,
        )
    };
    let (at_w2, window_then, revision_at_w2) = after_writes(3);
    let (at_w2w, window_after, revision_at_w2w) = after_writes(4);
    assert_eq!(window_then, None, "W2w had not been written");
    assert_eq!(window_after, Some(ClosedAs::Spent), "W2w had");
    assert!(at_w2.is_some());
    // The tick stopped right after W2, whose write is the last one: its own revision, exactly,
    // as W0's `covers` is exactly W0's.
    assert_eq!(
        at_w2,
        Some(revision_at_w2),
        "W2 sets `covers` to the revision it writes"
    );
    assert_eq!(at_w2w, at_w2, "W2w did not advance `covers`");
    assert!(
        revision_at_w2w > revision_at_w2,
        "though W2w did write a revision of its own"
    );
}

// ---- budgets and failures inside a window ----

#[test]
fn a_failed_requiesce_calls_nothing_and_closes_the_attempt_not_called() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().make_freeze_fail(true);
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::NotCalled);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "freeze-failed"
    );
    assert_eq!(lab.p.backend.channel.calls, 0);
    assert!(matches!(
        lab.p.backend.last_tick.clone().unwrap().blocked,
        Some(Blocked::Unverified(_))
    ));
    assert!(lab.lane_bytes() > 0, "nothing was deleted");
    // The freeze works again: the next window exports.
    lab.host().make_freeze_fail(false);
    lab.advance(2 * lab.policy().poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
}

#[test]
fn a_hung_requiesce_capture_or_call_is_abandoned_at_its_limit_the_child_is_killed_and_the_lock_released(
) {
    // The requiesce ran over its budget: the attempt closes not_called, with nothing sent.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.quiesce_takes = policy.quiesce + 1;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    assert_eq!(attempt.answer, AttemptAnswer::NotCalled);
    assert_eq!(attempt.reason.unwrap().kind, "step-timeout");
    assert_eq!(lab.p.backend.channel.calls, 0);
    assert_eq!(
        lab.host().abandoned(),
        1,
        "abandoned at its limit, the child killed"
    );
    assert_eq!(
        lab.p.backend.store().try_lock("a-later-holder"),
        Ok(true),
        "the lock was released"
    );

    // The capture ran over what the window can spare: the same.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.capture_takes = policy.quiesce + policy.export;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    assert_eq!(attempt.answer, AttemptAnswer::NotCalled);
    assert_eq!(attempt.reason.unwrap().kind, "step-timeout");
    assert_eq!(lab.p.backend.channel.calls, 0);
    assert_eq!(
        lab.host().abandoned(),
        1,
        "the capture was abandoned at its limit too"
    );
    assert_eq!(
        lab.p.backend.store().try_lock("a-later-holder"),
        Ok(true),
        "and the lock was released"
    );

    // The call ran over the client timeout: in doubt, the call scope killed, the lock released.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export + 1;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    assert_eq!(attempt.reason.unwrap().kind, "client-timeout");
    assert_eq!(
        lab.host().scope_kills(),
        1,
        "the child was killed when the client gave up"
    );
    // The call was made under a limit, the monotonic seconds the window had left, and ran past it.
    assert_eq!(lab.p.backend.channel.calls, 1);
    assert_eq!(lab.p.backend.channel.limits.len(), 1);
    assert!(lab.p.backend.channel.limits[0] <= policy.quiesce + policy.export);
    assert!(lab.p.backend.channel.limits[0] < lab.p.backend.channel.export_takes);
    assert_eq!(
        lab.p.backend.store().try_lock("a-later-holder"),
        Ok(true),
        "the lock was released"
    );
}

#[test]
fn a_stall_parked_between_reading_at_and_the_cli_run_meets_the_bound_without_a_step() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // No clock steps: every clock simply moves 301 s between `at` being read and the door
    // running, which is the one thing the bound exists to catch.
    lab.p.backend.channel.stall_before_call = 301;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::NotCalled);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "clock-bound"
    );
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "refused before the store was touched"
    );
    assert!(
        !lab.p.backend.channel.framed(&operation_id(INC, 1)),
        "the id is unspent"
    );
    // Inside the bound the same stall is accepted.
    lab.p.backend.channel.stall_before_call = 300;
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
}

#[test]
fn a_hung_delete_or_verify_is_abandoned_at_its_budget_and_retried() {
    // A delete that cannot finish inside its budget is abandoned at the limit (the child is
    // killed, and the fake records it), nothing is claimed, and the next fire retries.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.delete_takes = policy.delete + 1;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    assert_eq!(
        node.sections.teardown_disk,
        DiskState::PendingDelete,
        "no delete is claimed"
    );
    assert!(
        lab.host().abandoned() >= 1,
        "the step was killed at its limit"
    );
    assert!(matches!(
        lab.p.backend.last_tick.clone().unwrap().blocked,
        Some(Blocked::Unverified(_))
    ));
    assert!(lab.lane_bytes() > 0);
    lab.p.backend.faults.delete_takes = 0;
    lab.advance(2 * policy.poll_interval);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified,
        "retried and whole"
    );
    assert_eq!(lab.p.backend.channel.calls, 1, "and never exported again");

    // A verify that cannot finish is not a zero: nothing is proven until a measure completes.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.verify_takes = policy.verify + 1;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.teardown_disk, DiskState::DeletedUnverified);
    assert!(matches!(
        lab.p.backend.last_tick.clone().unwrap().blocked,
        Some(Blocked::Unverified(_))
    ));
    lab.p.backend.faults.verify_takes = 0;
    lab.advance(2 * policy.poll_interval);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );

    // The budget is the monotonic clock's: a wall clock stepped back while a root is deleted
    // does not give the delete more time.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.delete_takes = policy.delete / 2 + 1;
    lab.p.backend.faults.delete_wall_step = -policy.delete;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::PendingDelete,
        "two roots spent the budget; the third was abandoned although the wall clock says it is early"
    );
}

// ---- answers ----

#[test]
fn an_mb_error_without_a_receipt_maps_as_the_taxonomy_says() {
    let run = |change: &dyn Fn(&mut Lab)| {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        change(&mut lab);
        to_teardown(&mut lab);
        lab.advance(lab.policy().poll_interval);
        let attempt = lab.node().sections.export.attempts[0].clone();
        (lab, attempt)
    };
    // The store lost its seed: the channel's own text, first line only, and the window in doubt.
    let (lab, attempt) = run(&|lab| lab.p.backend.channel.lose_store());
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    let reason = attempt.reason.unwrap();
    assert_eq!(reason.kind, "channel-error");
    assert!(reason.detail.unwrap().to_string().contains("assignment"));
    assert_eq!(
        lab.node().sections.export.window.unwrap().closed_as,
        Some(ClosedAs::InDoubt)
    );
    // Anything else (an expired credential here): the same name, the first line of its text.
    let (_, attempt) = run(&|lab| {
        let mut store = lab.p.backend.store();
        let held: super::super::nodefiles::Credential =
            super::super::nodefiles::load(&store, super::super::nodefiles::NODE_CREDENTIAL)
                .expect("the node credential");
        super::super::nodefiles::save(
            &mut store,
            super::super::nodefiles::NODE_CREDENTIAL,
            &super::super::nodefiles::Credential { expires: 0, ..held },
        )
        .unwrap();
    });
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    let reason = attempt.reason.unwrap();
    assert_eq!(reason.kind, "channel-error");
    assert!(reason
        .detail
        .unwrap()
        .to_string()
        .contains("credential-expired"));
    // An actor the store does not authorize reaches the reaper as the door's own error.
    let (_, attempt) = run(&|lab| lab.p.backend.channel.unauthorize_every_actor());
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    let reason = attempt.reason.unwrap();
    assert_eq!(reason.kind, "channel-error");
    assert!(reason
        .detail
        .unwrap()
        .to_string()
        .contains("actor-not-authorized"));
    // A door that framed the operation and then failed: in doubt, the id is spent, and only the
    // first line of its text is kept.
    let (lab, attempt) = run(&|lab| {
        lab.p.backend.channel.fail_after_framing =
            Some("the door fell over\nsecond line: a stack of detail".to_owned());
    });
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    assert!(lab.p.backend.channel.framed(&operation_id(INC, 1)));
    let reason = attempt.reason.unwrap();
    assert_eq!(reason.kind, "channel-error");
    let detail = reason.detail.unwrap().to_string();
    assert!(detail.contains("the door fell over"), "{detail}");
    assert!(!detail.contains("second line"), "first line only: {detail}");
    // The general spent-operation error and a clock-bound refusal have their own names.
    let (_, attempt) = run(&|lab| lab.p.backend.channel.force_spent_error = 1);
    assert_eq!(attempt.answer, AttemptAnswer::SpentError);
    assert_eq!(attempt.reason.unwrap().kind, "spent-error");
    let (_, attempt) = run(&|lab| lab.p.backend.channel.skew = 301);
    assert_eq!(attempt.answer, AttemptAnswer::NotCalled);
    assert_eq!(attempt.reason.unwrap().kind, "clock-bound");
}

#[test]
fn answer_kinds_set_export_state_rescue_and_undeclared_as_the_table_says() {
    let window = |change: &dyn Fn(&mut Lab)| {
        let mut lab = Lab::new();
        let _ = lab.establish_with(with_evidence).expect("establishes");
        lab.host().write_file("/work/outputs/result.txt", 128);
        change(&mut lab);
        to_teardown(&mut lab);
        lab.advance(lab.policy().poll_interval);
        lab.node().sections.export
    };
    // exported: state exported, the rescue present or empty, `undeclared` set, remaining cleared.
    let export = window(&|_| {});
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.rescue, Some(RescueState::Empty));
    assert_eq!(export.undeclared.as_deref(), Some(UNDECLARED));
    assert!(export.remaining.is_empty());
    // What the row keeps is what the door said, not a sentence of the reaper's own.
    let export = window(&|lab| {
        lab.p.backend.channel.undeclared_text = Some("the door's own sentence".to_owned());
    });
    assert_eq!(
        export.undeclared.as_deref(),
        Some("the door's own sentence")
    );
    let export = window(&|lab| dirty(lab, 2));
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.rescue, Some(RescueState::Present));
    // exported with a failed check: partial, the passed outputs only, the rescue unchanged.
    let export = window(&|lab| lab.p.backend.channel.lie_hash = true);
    assert_eq!(export.state, ExportState::Partial);
    assert!(export.receipts.is_empty());
    assert!(export
        .remaining
        .iter()
        .all(|r| r.name == "receipt-mismatch"));
    assert_eq!(
        export.rescue,
        Some(RescueState::Empty),
        "the receipt carries the proof of an empty rescue: the row says so although a check failed"
    );
    // partial: what landed is recorded, the rest is remaining by code.
    let export = window(&|lab| {
        dirty(lab, 1);
        lab.p.backend.channel.stop_after = Some(1);
    });
    assert_eq!(export.state, ExportState::Partial);
    assert!(!export.receipts.is_empty());
    assert!(export.receipts.len() < 3, "not everything landed");
    assert!(!export.remaining.is_empty());
    assert_eq!(export.rescue, None, "the bundle did not pass: unchanged");
    // A partial answer whose bundle landed says `present`; one carrying the proof says `empty`.
    let export = window(&|lab| {
        dirty(lab, 1);
        lab.p.backend.channel.stop_after = Some(2);
    });
    assert_eq!(export.state, ExportState::Partial);
    assert_eq!(export.rescue, Some(RescueState::Present));
    let export = window(&|lab| lab.p.backend.channel.stop_after = Some(1));
    assert_eq!(export.state, ExportState::Partial);
    assert_eq!(export.rescue, Some(RescueState::Empty));
    assert_eq!(
        export.undeclared.as_deref(),
        Some(UNDECLARED),
        "a partial answer sets it too"
    );
    // refused: the state follows, and `rescue-missing` sets the rescue to missing.
    let export = window(&|lab| {
        dirty(lab, 1);
        lab.p.backend.channel.refuse_all = Some("down".to_owned());
    });
    assert_eq!(export.state, ExportState::Refused);
    assert!(export.receipts.is_empty());
    assert_eq!(export.rescue, None, "refused for another reason: unchanged");
    assert_eq!(
        export.undeclared, None,
        "a refusal says nothing of the rest"
    );
    let export = window(&|lab| {
        dirty(lab, 1);
        lab.host().make_bundle_fail(true);
        lab.p.backend.channel.refuse_all = Some("down".to_owned());
    });
    assert_eq!(export.state, ExportState::Refused);
    assert_eq!(export.rescue, Some(RescueState::Missing));
    // The same missing bundle in a partial answer is NOT the refused row: `missing` is reserved
    // for a refused answer, so the row leaves the rescue alone and names the code in remaining.
    let export = window(&|lab| {
        dirty(lab, 1);
        lab.host().make_bundle_fail(true);
    });
    assert_eq!(export.state, ExportState::Partial);
    assert_eq!(export.rescue, None);
    assert!(export
        .remaining
        .iter()
        .any(|r| r.name == "rescue-missing" && r.output_id.is_none()));
    // spent, in doubt, not called: nothing changes.
    for change in [
        (&|lab: &mut Lab| lab.p.backend.channel.force_spent = 3) as &dyn Fn(&mut Lab),
        &|lab: &mut Lab| lab.p.backend.channel.skew = 301,
        &|lab: &mut Lab| lab.p.backend.channel.fail_after_framing = Some("x".to_owned()),
    ] {
        let export = window(change);
        assert_eq!(export.state, ExportState::None);
        assert!(export.receipts.is_empty() && export.remaining.is_empty());
        assert_eq!(export.rescue, None);
        assert_eq!(export.undeclared, None);
    }
}

#[test]
fn a_spent_in_doubt_or_not_called_answer_leaves_a_prior_partial_row_alone() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.lie_hash = true;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let before = lab.node().sections.export;
    assert_eq!(before.state, ExportState::Partial);
    lab.p.backend.channel.lie_hash = false;
    for change in [
        (&|lab: &mut Lab| lab.p.backend.channel.force_spent = 3) as &dyn Fn(&mut Lab),
        &|lab: &mut Lab| lab.p.backend.channel.skew = 301,
        &|lab: &mut Lab| lab.p.backend.channel.fail_after_framing = Some("x".to_owned()),
    ] {
        change(&mut lab);
        lab.advance(policy.poll_interval);
        let after = lab.node().sections.export;
        assert_eq!(after.state, before.state);
        assert_eq!(after.remaining, before.remaining);
        assert_eq!(after.receipts, before.receipts);
        assert_eq!(after.rescue, before.rescue);
        lab.p.backend.channel.force_spent = 0;
        lab.p.backend.channel.skew = 0;
        lab.p.backend.channel.fail_after_framing = None;
    }
}

#[test]
fn undeclared_bytes_stay_behind_and_the_receipt_says_so() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.host().write_file("/work/outputs/scratch.bin", 4096);
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_eq!(
        export.state,
        ExportState::Exported,
        "an undeclared file does not block the export"
    );
    assert_eq!(export.undeclared.as_deref(), Some(UNDECLARED));
    assert!(
        export.receipts.iter().all(|r| r.output_id != "scratch.bin"),
        "it is not in the receipts"
    );
    let JournalResult::Listing(listing) = copies_listing(&lab) else {
        panic!("a listing was harvested");
    };
    assert!(listing
        .operations
        .iter()
        .flat_map(|op| &op.exported)
        .all(|entry| !entry.destination.locator.contains("scratch")));
    assert_eq!(lab.lane_bytes(), 0, "and it died with the lane");
}

use super::super::export::JournalResult;

fn copies_listing(lab: &Lab) -> JournalResult {
    let prefix = lab.node().sections.export.journal.prefix;
    let (_, body) = lab
        .p
        .backend
        .journal
        .read_prefix(&prefix)
        .into_iter()
        .last()
        .expect("a harvested copy");
    serde_json::from_str::<super::super::export::JournalObject>(&body)
        .unwrap()
        .result
}

#[test]
fn the_receipts_reason_detail_is_the_entrys_own_detail() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 1);
    lab.host().make_bundle_fail(true);
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    let reason = attempt
        .reason
        .expect("a request-level refusal names itself");
    assert_eq!(reason.kind, "rescue-missing");
    assert_eq!(
        reason.detail,
        Some(serde_json::json!(
            "neither a bundle nor the proof of an empty rescue"
        )),
        "the channel's own words, not ours"
    );
}

#[test]
fn the_check_reads_the_destination_scheme_and_never_the_cold_storage_sentence() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().write_file("/work/outputs/handoff.md", 64);
    let store = lab.p.backend.store();
    let declaration: Declaration = load(&store, DECLARATION).unwrap();
    let manifest = lab
        .host()
        .read_outputs(&declaration.incarnation_root, &declaration.outputs)
        .into_iter()
        .collect();
    let handoff_facts = lab
        .host()
        .read_outputs(&declaration.incarnation_root, &declaration.outputs)
        .into_iter()
        .find(|(id, _)| id == "handoff");
    let sha = handoff_facts.unwrap().1.expect("the handoff exists").sha256;
    let mut receipt = ExportReceipt {
        assignment_id: declaration.assignment_id.clone(),
        operation_id: operation_id(INC, 1),
        status: ReceiptStatus::Exported,
        teardown_allowed: true,
        exported: vec![super::super::channel::ExportedEntry {
            output_id: "handoff".to_owned(),
            kind: OutputKind::LargeEvidence,
            commit: "head-1".to_owned(),
            sha256: sha,
            bytes: 1,
            destination: Destination {
                store: "tree".to_owned(),
                locator: "/cold/aa".to_owned(),
            },
            expires_at: 0,
            owner: "lane-owner".to_owned(),
        }],
        refused: Vec::new(),
        empty_rescue: None,
        deadline: None,
        undeclared: UNDECLARED.to_owned(),
        cold_storage: "kept on manifold, off the node".to_owned(),
    };
    let verdict = check_receipt(&receipt, &declaration, &manifest);
    assert!(
        verdict
            .remaining
            .iter()
            .any(|r| r.name == "destination-on-node" && r.output_id.as_deref() == Some("handoff")),
        "the sentence says manifold, the scheme says tree: the scheme wins: {:?}",
        verdict.remaining
    );
    // And the other way: a sentence that says "local" does not turn a manifold tag into one.
    receipt.exported[0].destination = Destination {
        store: "manifold".to_owned(),
        locator: "bucket/aa".to_owned(),
    };
    receipt.cold_storage = "kept on the node, local only".to_owned();
    let verdict = check_receipt(&receipt, &declaration, &manifest);
    assert!(
        !verdict
            .remaining
            .iter()
            .any(|r| r.name == "destination-on-node"),
        "{:?}",
        verdict.remaining
    );
}

#[test]
fn an_exported_entry_with_a_wrong_hash_and_a_local_destination_gets_the_destination_code() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let store = lab.p.backend.store();
    let declaration: Declaration = load(&store, DECLARATION).unwrap();
    let manifest = lab
        .host()
        .read_outputs(&declaration.incarnation_root, &declaration.outputs)
        .into_iter()
        .collect();
    let receipt = ExportReceipt {
        assignment_id: declaration.assignment_id.clone(),
        operation_id: operation_id(INC, 1),
        status: ReceiptStatus::Exported,
        teardown_allowed: true,
        exported: vec![super::super::channel::ExportedEntry {
            output_id: "handoff".to_owned(),
            kind: OutputKind::LargeEvidence,
            commit: "head-1".to_owned(),
            sha256: "not-the-hash".to_owned(),
            bytes: 1,
            destination: Destination {
                store: "local-only".to_owned(),
                locator: "/cold/aa".to_owned(),
            },
            expires_at: 0,
            owner: "lane-owner".to_owned(),
        }],
        refused: Vec::new(),
        empty_rescue: None,
        deadline: None,
        undeclared: UNDECLARED.to_owned(),
        cold_storage: String::new(),
    };
    let verdict = check_receipt(&receipt, &declaration, &manifest);
    let for_handoff: Vec<_> = verdict
        .remaining
        .iter()
        .filter(|r| r.output_id.as_deref() == Some("handoff"))
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(
        for_handoff,
        vec!["destination-on-node"],
        "one code, the destination's"
    );
    assert!(verdict.passed.is_empty());
}

// ---- the receipts, the expiry and the retry ----

#[test]
fn receipts_only_grow_and_delete_never_rests_on_them() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    dirty(&lab, 1);
    to_teardown(&mut lab);
    let declared: std::collections::BTreeSet<String> = lab
        .row()
        .declared_outputs
        .iter()
        .map(|output| output.output_id.clone())
        .collect();
    assert_eq!(
        declared.len(),
        3,
        "the handoff, the evidence and the bundle"
    );
    let held = |lab: &Lab| -> Vec<String> {
        lab.node()
            .sections
            .export
            .receipts
            .iter()
            .map(|receipt| receipt.output_id.clone())
            .collect()
    };
    // Two objects land, the third is refused: a partial that remembers what it holds.
    lab.p.backend.channel.stop_after = Some(2);
    lab.advance(policy.poll_interval);
    let first = lab.node().sections.export.receipts.clone();
    assert_eq!(first.len(), 2);
    assert_eq!(lab.node().sections.export.state, ExportState::Partial);
    // The third lands now, but a destination that held one of the first two cannot be read back,
    // so the answer is again a partial. The receipts of the two windows together name every
    // declared output, and still nothing may be deleted on their account.
    lab.p.backend.channel.stop_after = None;
    lab.p
        .backend
        .channel
        .unreadable
        .insert(first[0].destination.locator.clone());
    lab.advance(policy.poll_interval);
    let node = lab.node();
    let second = node.sections.export.receipts.clone();
    assert!(second.starts_with(&first), "they only grow");
    assert_eq!(
        held(&lab)
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        declared,
        "the receipts cover every declared output"
    );
    assert_eq!(
        node.sections.export.state,
        ExportState::Partial,
        "while the answer in hand is not whole"
    );
    assert!(
        lab.lane_bytes() > 0,
        "an answer that is not exported deletes nothing, whatever the receipts hold"
    );
    assert_eq!(lab.count(&Action::Deleted), 0);
    // A refusal of everything keeps them and deletes nothing either.
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Refused);
    assert!(
        node.sections.export.receipts.starts_with(&second),
        "they only grow"
    );
    assert_eq!(lab.count(&Action::Deleted), 0);
    // A whole answer: delete follows the answer, and the receipts did not shrink for it.
    lab.p.backend.channel.refuse_all = None;
    lab.p.backend.channel.unreadable.clear();
    lab.advance(2 * policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    assert!(node.sections.export.receipts.starts_with(&second));
    assert_eq!(node.sections.teardown_disk, DiskState::DeletedVerified);
}

#[test]
fn expires_at_is_pinned_for_the_incarnation_and_a_recomputed_one_turns_spent_into_the_general_error(
) {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    lab.advance(4 * policy.poll_interval);
    let first = lab.p.backend.channel.requests[0].0.clone();
    let teardown_start = lab.node().teardown_start.expect("teardown began");
    assert_eq!(first.expires_at, teardown_start + policy.salvage_retention);
    assert!(lab.p.backend.channel.requests.len() >= 3);
    assert!(
        lab.p
            .backend
            .channel
            .requests
            .iter()
            .all(|(request, _)| request.expires_at == first.expires_at),
        "every window, every attempt, one expiry"
    );
    // The same id sent again with a recomputed expiry is not a retry: it is the general error.
    let mut changed: ExportRequest = first.clone();
    changed.expires_at += 3600;
    let auth = lab.p.backend.channel.requests[0].1.clone();
    let outcome = lab
        .p
        .backend
        .channel
        .export(&auth, "assignment-1", &changed);
    assert!(
        matches!(
            outcome,
            Err(super::super::channel::ChannelError::SpentOperation(_))
        ),
        "{outcome:?}"
    );
}

#[test]
fn the_node_credential_is_minted_bound_and_every_reaper_call_runs_under_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let store = lab.p.backend.store();
    let credential: super::super::nodefiles::Credential =
        super::super::nodefiles::load(&store, super::super::nodefiles::NODE_CREDENTIAL)
            .expect("the node credential");
    let declaration: Declaration =
        super::super::nodefiles::load(&store, super::super::nodefiles::DECLARATION)
            .expect("the declaration");
    assert_eq!(credential.incarnation, INC);
    assert_eq!(credential.assignment_id, declaration.assignment_id);
    assert_eq!(credential.slot_root, declaration.incarnation_root);
    assert_eq!(
        credential.object_prefix,
        super::super::channel::object_prefix_of(&lab.p.backend.channel_config().cold_home)
    );
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let requests = &lab.p.backend.channel.requests;
    assert!(!requests.is_empty());
    let bound = super::super::export::auth_from(&credential);
    assert!(
        requests.iter().all(|(_, auth)| *auth == bound),
        "the reaper presents the minted credential and no other"
    );
    assert!(requests
        .iter()
        .all(|(request, _)| request.slot_root == credential.slot_root));
}

#[test]
fn retry_is_a_fresh_window_that_carries_its_own_rescue() {
    // A lane whose rescue changes between two windows: the retry builds its own bundle from its
    // own evidence, and what lands, and what the row holds, is that one.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 2);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
    let bundle_path = lab.host().disk(&format!(
        "{}/{}",
        declaration.incarnation_root,
        declaration.bundle().path
    ));
    lab.advance(policy.poll_interval);
    let first_bundle = std::fs::read_to_string(&bundle_path).expect("the first window built one");
    assert_eq!(lab.node().sections.export.state, ExportState::Refused);
    assert!(lab.node().sections.export.receipts.is_empty());
    dirty(&lab, 3); // what the lane's repository holds now is not what it held then
    lab.p.backend.channel.refuse_all = None;
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.rescue, Some(RescueState::Present));
    let requests = &lab.p.backend.channel.requests;
    let (first, last) = (&requests[0].0, &requests[requests.len() - 1].0);
    assert_ne!(first.op, last.op, "a fresh id");
    assert!(last.t0 > first.t0, "a fresh window");
    assert!(
        first.empty_rescue.is_none() && last.empty_rescue.is_none(),
        "each carries the bundle's case"
    );
    let (first_attempt, last_attempt) = (
        &export.attempts[0],
        &export.attempts[export.attempts.len() - 1],
    );
    let (first_evidence, last_evidence) = (
        first_attempt.evidence.clone().expect("a digest"),
        last_attempt.evidence.clone().expect("a digest"),
    );
    assert_ne!(
        first_evidence, last_evidence,
        "the digest was taken again, over what the lane holds now"
    );
    // The fake builds a bundle from the digest it is given, so each bundle names its own.
    let bundle_of = |evidence: &str| format!("bundle:head-1:{evidence}");
    assert_eq!(first_bundle, bundle_of(&first_evidence));
    let sha = |text: String| -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    // The receipt the row holds for the bundle is the retry's: its hash is the hash of what the
    // retry built, not of the first window's bundle, and the attempt that placed it is the last.
    let bundle = export
        .receipts
        .iter()
        .find(|receipt| receipt.output_id == declaration.bundle().output_id)
        .expect("a receipt for the bundle");
    assert_eq!(bundle.operation_id, last.op);
    assert_eq!(bundle.sha256, sha(bundle_of(&last_evidence)));
    assert_ne!(bundle.sha256, sha(first_bundle));

    // A clean retry carries a proof of its own window: quiesced and captured after that window
    // began and before the reading its call was made on.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    lab.p.backend.channel.refuse_all = None;
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_eq!(lab.node().sections.export.rescue, Some(RescueState::Empty));
    let requests = &lab.p.backend.channel.requests;
    let (first, last) = (&requests[0].0, &requests[requests.len() - 1].0);
    let (first_proof, last_proof) = (
        first
            .empty_rescue
            .as_ref()
            .expect("the first carries a proof"),
        last.empty_rescue.as_ref().expect("so does the retry"),
    );
    for (request, proof) in [(first, first_proof), (last, last_proof)] {
        assert!(
            request.t0 <= proof.quiesced_at,
            "quiesced inside its window"
        );
        assert!(proof.quiesced_at <= proof.captured_at);
        assert!(proof.captured_at <= request.at, "read before the call");
    }
    assert!(
        last_proof.quiesced_at > first_proof.quiesced_at
            && last_proof.captured_at > first_proof.captured_at,
        "the retry's proof is not the first window's, carried forward"
    );
}

#[test]
fn the_rescue_and_the_evidence_cover_every_local_ref_and_the_stash() {
    // A lane with nothing unpushed on its checked-out branch is still not clean while another
    // local ref is unpushed or a stash entry exists: the record of an empty rescue is refused to
    // it, and the bundle goes instead.
    let run = |state: GitState| {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        lab.host().set_git(CHECKOUT, &state);
        to_teardown(&mut lab);
        lab.advance(lab.policy().poll_interval);
        (
            lab.p.backend.channel.requests[0].0.empty_rescue.clone(),
            lab.host().rescues_made(),
            lab.node().sections.export.rescue,
        )
    };
    let clean = GitState {
        head: "head-1".to_owned(),
        upstream: "origin/main".to_owned(),
        ..GitState::default()
    };
    let (proof, bundles, rescue) = run(clean.clone());
    assert!(proof.is_some() && bundles == 0);
    assert_eq!(rescue, Some(RescueState::Empty));
    let (proof, bundles, rescue) = run(GitState {
        stash: 1,
        ..clean.clone()
    });
    assert!(proof.is_none() && bundles == 1, "a stash entry is rescued");
    assert_eq!(rescue, Some(RescueState::Present));
    let (proof, bundles, _) = run(GitState {
        refs: vec!["refs/heads/side".to_owned()],
        ..clean.clone()
    });
    assert!(
        proof.is_none() && bundles == 1,
        "another local ref is rescued"
    );

    // The evidence digest the attempt records covers each of them: varied one at a time from the
    // same clean lane, every variant reads differently, and the same state reads the same. With
    // the channel down the lane stays, so the bundle it built can be read as well.
    let inspect = |state: GitState| -> (String, Option<String>) {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        lab.host().set_git(CHECKOUT, &state);
        lab.p.backend.channel.refuse_all = Some("down".to_owned());
        to_teardown(&mut lab);
        lab.advance(lab.policy().poll_interval);
        let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
        let bundle = std::fs::read_to_string(lab.host().disk(&format!(
            "{}/{}",
            declaration.incarnation_root,
            declaration.bundle().path
        )))
        .ok();
        let evidence = lab.node().sections.export.attempts[0]
            .evidence
            .clone()
            .expect("the attempt recorded its digest");
        (evidence, bundle)
    };
    let (base, base_bundle) = inspect(clean.clone());
    assert_eq!(
        inspect(clean.clone()).0,
        base,
        "the same state reads the same"
    );
    assert!(base_bundle.is_none(), "a clean lane builds none");
    let variants = [
        (
            "head",
            GitState {
                head: "head-2".to_owned(),
                ..clean.clone()
            },
        ),
        (
            "upstream",
            GitState {
                upstream: "origin/other".to_owned(),
                ..clean.clone()
            },
        ),
        (
            "unpushed commits",
            GitState {
                unpushed: 1,
                ..clean.clone()
            },
        ),
        (
            "tracked change",
            GitState {
                dirty: true,
                ..clean.clone()
            },
        ),
        (
            "untracked content",
            GitState {
                untracked_bytes: 64,
                ..clean.clone()
            },
        ),
        (
            "stash",
            GitState {
                stash: 1,
                ..clean.clone()
            },
        ),
        (
            "more untracked bytes",
            GitState {
                untracked_bytes: 128,
                ..clean.clone()
            },
        ),
        (
            "another ref",
            GitState {
                refs: vec!["refs/heads/side".to_owned()],
                ..clean.clone()
            },
        ),
        (
            "a different ref",
            GitState {
                refs: vec!["refs/heads/other".to_owned()],
                ..clean.clone()
            },
        ),
        (
            "two refs, the same one among them",
            GitState {
                refs: vec!["refs/heads/side".to_owned(), "refs/heads/other".to_owned()],
                ..clean.clone()
            },
        ),
    ];
    let mut seen = vec![base.clone()];
    for (what, state) in variants {
        let head = state.head.clone();
        let (evidence, bundle) = inspect(state);
        assert!(
            !seen.contains(&evidence),
            "{what} does not change the digest (or equals another variant's)"
        );
        seen.push(evidence.clone());
        // A lane that is not clean gets a bundle, and the bundle is the one built from that
        // digest: the rescue and the evidence are one set of facts.
        if what != "head" && what != "upstream" {
            assert_eq!(
                bundle.as_deref(),
                Some(format!("bundle:{head}:{evidence}").as_str()),
                "{what}"
            );
        }
    }
}

// ---- ordering inside a tick ----

#[test]
fn the_harvest_runs_after_the_window_and_after_delete_and_verify_and_before_step_6() {
    // With the destination down the harvest fails, and the tick shows where it was tried: once,
    // after the window and after delete and verify (design section 8), never before them.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.journal.set_unreachable(true);
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let actions = actions_of_last_tick(&lab);
    let at = |needle: &dyn Fn(&Action) -> bool| -> Vec<usize> {
        actions
            .iter()
            .enumerate()
            .filter(|(_, a)| needle(a))
            .map(|(i, _)| i)
            .collect()
    };
    let attempt = at(&|a| matches!(a, Action::ExportAttempt(_)))[0];
    let harvests = at(&|a| matches!(a, Action::HarvestFailed(_)));
    let verified = at(&|a| *a == Action::Verified)[0];
    assert_eq!(
        harvests.len(),
        1,
        "one harvest, at the end of the tick: {actions:?}"
    );
    assert!(attempt < verified && verified < harvests[0], "{actions:?}");

    // With the destination up, the whole tick runs in the design's order: the window, then delete
    // and verify, then the harvest that covers what they wrote.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let actions = actions_of_last_tick(&lab);
    let first = |needle: &dyn Fn(&Action) -> bool| {
        actions
            .iter()
            .position(needle)
            .unwrap_or_else(|| panic!("an action is missing from {actions:?}"))
    };
    let attempt = first(&|a| matches!(a, Action::ExportAttempt(_)));
    let deleted = first(&|a| *a == Action::Deleted);
    let verified = first(&|a| *a == Action::Verified);
    let acked = first(&|a| matches!(a, Action::HarvestAcked(_)));
    assert!(
        attempt < deleted && deleted < verified && verified < acked,
        "{actions:?}"
    );
    assert!(!actions.contains(&Action::Stranded));

    // At and after H the harvest comes before step (6)'s label.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.journal.set_unreachable(true);
    let horizon = refuse_until_before_horizon(&mut lab, 1);
    lab.advance(lab.policy().poll_interval);
    let stranded_tick = lab
        .p
        .backend
        .reports
        .iter()
        .map(|(_, report)| report.actions.clone())
        .find(|actions| actions.contains(&Action::Stranded))
        .expect("stranded was set");
    let harvest = stranded_tick
        .iter()
        .position(|a| matches!(a, Action::HarvestFailed(_)))
        .expect("the harvest was tried on that fire");
    let stranded = stranded_tick
        .iter()
        .position(|a| *a == Action::Stranded)
        .unwrap();
    assert!(harvest < stranded, "{stranded_tick:?}");
    assert!(lab.p.backend.node_clock.now() >= horizon);
}

#[test]
fn the_wall_clock_stepping_back_cannot_stretch_the_lock_hold() {
    // One tick whose every step takes time, with the wall clock stepped back by a minute at one
    // step or none. The hold is the lock's life on the monotonic clock, and the lock is free at
    // the end whatever the wall clock did.
    let hold = |step: Option<&str>| -> (Secs, bool, DiskState) {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        to_teardown(&mut lab);
        let faults = &mut lab.p.backend.faults;
        faults.quiesce_takes = 7;
        faults.capture_takes = 11;
        faults.delete_takes = 13;
        faults.verify_takes = 17;
        match step {
            Some("freeze") => faults.freeze_wall_step = -60,
            Some("capture") => faults.capture_wall_step = -60,
            Some("delete") => faults.delete_wall_step = -60,
            _ => {}
        }
        // The lease ends now, on the node's clocks; the fire is the one tick measured.
        lab.p.backend.node_clock.advance(1);
        lab.p.backend.mono.advance(1);
        let before = lab.p.backend.mono.now();
        lab.p.backend.tick_now();
        let held = lab.p.backend.mono.now() - before;
        let mut store = lab.p.backend.store();
        let free = store.try_lock("probe") == Ok(true);
        if free {
            store.unlock("probe").unwrap();
        }
        (held, free, lab.node().sections.teardown_disk)
    };
    let policy = PlacementPolicy::proposal();
    let budgets = policy.quiesce + policy.export + policy.delete + policy.verify + policy.harvest;
    let (plain, free, disk) = hold(None);
    assert!(
        plain >= 7 + 11 + 13 + 17,
        "every step's time is in the hold: {plain}"
    );
    assert!(
        plain <= budgets,
        "and the hold is inside the budgets: {plain}"
    );
    assert!(free, "the lock is released at the end of the tick");
    assert_eq!(disk, DiskState::DeletedVerified);
    // A step back while the root is deleted is nothing to the hold: same time, same end.
    let (stepped, free, disk) = hold(Some("delete"));
    assert_eq!(
        stepped, plain,
        "a wall clock that steps back stretches nothing"
    );
    assert!(free);
    assert_eq!(disk, DiskState::DeletedVerified);
    // A step back at the freeze or the capture breaks the chain the export is called on: the
    // window closes without a call and nothing is deleted, in less time than the whole tick and
    // inside the budgets, with the lock released.
    for step in ["freeze", "capture"] {
        let (held, free, disk) = hold(Some(step));
        assert!(held < plain && held <= budgets, "{step}: {held}");
        assert!(free, "{step}: the lock is released");
        assert_ne!(
            disk,
            DiskState::DeletedVerified,
            "{step}: nothing was deleted"
        );
    }
}

#[test]
fn the_stub_handoff_is_written_after_the_freeze_and_before_the_evidence_digest_under_the_outputs_allocation_and_never_dirties_the_checkout(
) {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    std::fs::remove_file(lab.host().disk("/work/outputs/handoff.md")).unwrap();
    lab.advance(lab.policy().poll_interval);
    assert!(lab.host().frozen());
    assert_eq!(
        std::fs::read_to_string(lab.host().disk("/work/outputs/handoff.md")).unwrap(),
        "teardown: expiry"
    );
    // The recorded digest was taken with the stub in place: recomputing it now, from the same
    // frozen lane, gives the same answer.
    let store = lab.p.backend.store();
    let declaration: Declaration = load(&store, DECLARATION).unwrap();
    let recorded = lab.node().sections.export.attempts[0]
        .evidence
        .clone()
        .unwrap();
    let again = lab.host().evidence(
        &declaration.checkout(),
        &declaration.incarnation_root,
        &declaration.outputs,
        &declaration.bundle().path,
    );
    assert_eq!(recorded, again);
    // And it is a different digest from the one the lane would have without the stub.
    std::fs::remove_file(lab.host().disk("/work/outputs/handoff.md")).unwrap();
    let without = lab.host().evidence(
        &declaration.checkout(),
        &declaration.incarnation_root,
        &declaration.outputs,
        &declaration.bundle().path,
    );
    assert_ne!(
        recorded, without,
        "the stub is part of what the digest covers"
    );
    // The checkout holds none of it: a lane that was clean proved it, with the stub in the tree,
    // and the proof is read from the checkout the stub would have dirtied.
    assert!(!lab.host().disk("/work/checkout/handoff.md").exists());
    let first = lab.p.backend.channel.requests[0].0.clone();
    let proof = first.empty_rescue.expect("a clean lane proves it is clean");
    assert!(proof.porcelain_status.is_empty() && proof.ahead == 0);
    // The order of it, from what the node was asked, in the first window: freeze, then the stub
    // written into a frozen lane, then the digest that covers it.
    let events = lab.host().events();
    let freeze = events.iter().position(|e| e == "freeze").expect("frozen");
    // (The lane's own handoff, written while it ran, precedes the freeze and is not the stub.)
    let after = &events[freeze..];
    let stub = after
        .iter()
        .position(|e| e.starts_with("write /work/outputs/handoff.md"))
        .expect("the stub was written after the freeze");
    let digest = after
        .iter()
        .position(|e| e == "evidence")
        .expect("the digest was taken");
    assert!(stub < digest, "before the evidence digest: {events:?}");
    assert!(
        after[stub].ends_with("frozen=true"),
        "written into a frozen lane: {events:?}"
    );
    // And the check is not vacuous: a file in the checkout is dirt to the proof.
    lab.host().write_file("/work/checkout/handoff.md", 8);
    let facts = lab
        .host()
        .git_facts(&declaration.checkout())
        .expect("a checkout");
    assert!(
        !facts.porcelain.is_empty(),
        "a stub written into the checkout would have been seen"
    );
}

#[test]
fn each_window_quiesces_again_and_captures_after_its_own_t0_and_a_continuation_does_not() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 2;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        answers(&lab),
        vec![
            AttemptAnswer::SpentReceipt,
            AttemptAnswer::SpentReceipt,
            AttemptAnswer::Exported
        ]
    );
    assert_eq!(export.n, 3);
    assert_eq!(
        lab.host().freezes(),
        1,
        "three calls in one window freeze the lane once"
    );
    assert_eq!(lab.p.backend.channel.calls, 3);
}

// ---- the lane's own boundary ----

#[test]
fn the_lane_handle_writes_its_declared_outputs_and_handoff_under_the_outputs_root_and_nowhere_outside_the_lane_roots(
) {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    // Its declared outputs, and the handoff, under the outputs allocation: allowed.
    assert!(lab
        .p
        .backend
        .lane_writes("/work/outputs/handoff.md", 64)
        .is_ok());
    assert!(lab
        .p
        .backend
        .lane_writes("/work/outputs/rescue.bundle", 64)
        .is_ok());
    assert!(lab
        .p
        .backend
        .lane_writes("/work/checkout/notes.txt", 8)
        .is_ok());
    // Outside every lane root, through a `..`, or in the contract directory: refused.
    for path in [
        "/work/elsewhere.txt",
        "/etc/passwd",
        "/work/outputs/../checkout/../../etc/x",
        "/work/outputs-extra/x",
        "relative/x",
    ] {
        assert!(lab.p.backend.lane_writes(path, 8).is_err(), "{path}");
    }
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
    let contract = declaration
        .allocations
        .iter()
        .find(|allocation| allocation.category == Category::Contract)
        .and_then(|allocation| allocation.path.clone())
        .expect("the contract allocation has a path");
    assert!(
        lab.p
            .backend
            .lane_writes(&format!("{contract}/declaration.json"), 8)
            .is_err(),
        "the contract directory is not a lane root: {contract}"
    );
    // What the lane wrote there is what the export takes.
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert!(export.receipts.iter().any(|r| r.output_id == "handoff"));
}

#[test]
fn the_incarnation_root_contains_the_checkout_and_the_outputs_allocation_and_a_link_out_is_refused()
{
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let store = lab.p.backend.store();
    let declaration: Declaration = load(&store, DECLARATION).unwrap();
    assert_eq!(declaration.incarnation_root, "/work");
    assert!(declaration.checkout().starts_with("/work/"));
    assert!(declaration
        .output_abs(&declaration.handoff)
        .starts_with("/work/outputs/"));
    // A link from the lane out to somewhere else under the root is not followed: the handoff is
    // replaced by a link to a file in the checkout, and the door refuses it by name.
    lab.p.backend.channel.refuse_all = None;
    to_teardown(&mut lab);
    let handoff = lab.host().disk("/work/outputs/handoff.md");
    std::fs::remove_file(&handoff).unwrap();
    lab.host().write_file("/work/checkout/secret.txt", 16);
    std::os::unix::fs::symlink(lab.host().disk("/work/checkout/secret.txt"), &handoff).unwrap();
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_ne!(export.state, ExportState::Exported);
    assert!(export
        .remaining
        .iter()
        .any(|r| r.name == "output-escapes-slot" && r.output_id.as_deref() == Some("handoff")));
    assert!(lab.lane_bytes() > 0, "nothing was deleted");
}

// ---- fail-closed behaviour (review blockers) ----

#[test]
fn an_unreadable_manifest_is_a_contract_the_reaper_never_acts_on() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let mut store = lab.p.backend.store();
    store
        .write(super::super::nodefiles::MANIFEST, "{not json")
        .unwrap();
    lab.advance(policy.lane_lease + HOUR);
    let node = lab.node();
    assert_eq!(node.last_outcome.as_deref(), Some("contract_unreadable"));
    assert_eq!(
        node.sections.teardown_disk,
        DiskState::NotStarted,
        "nothing was deleted"
    );
    assert!(lab.lane_bytes() > 0, "every lane byte is still there");
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "and nothing was exported either"
    );
}

#[test]
fn a_failed_bundle_rebuild_never_presents_a_stale_or_planted_rescue_file() {
    // A bundle is built for the first window; the evidence then changes (a stash entry appears)
    // and the rebuild fails. The old file must not stand in for the new rescue.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 2);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    assert!(
        lab.host().disk("/work/outputs/rescue.bundle").exists(),
        "the first bundle was built"
    );
    lab.host().set_git(
        CHECKOUT,
        &GitState {
            head: "head-1".to_owned(),
            upstream: "origin/main".to_owned(),
            unpushed: 2,
            stash: 1,
            ..GitState::default()
        },
    );
    lab.host().make_bundle_fail(true);
    lab.p.backend.channel.refuse_all = None;
    lab.advance(policy.poll_interval);
    assert!(
        !lab.host().disk("/work/outputs/rescue.bundle").exists(),
        "the stale file was cleared before the rebuild, and the failed rebuild left none"
    );
    let export = lab.node().sections.export;
    assert_ne!(export.state, ExportState::Exported);
    assert!(export
        .remaining
        .iter()
        .any(|r| r.name == "rescue-missing" && r.output_id.is_none()));
    assert!(
        lab.lane_bytes() > 0,
        "a lane whose rescue is missing is not deleted"
    );
    // A file the lane plants at the rescue path is no bundle: a clean lane's proof stands.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    lab.host().write_file("/work/outputs/rescue.bundle", 32);
    lab.advance(policy.poll_interval);
    let (request, _) = lab.p.backend.channel.requests[0].clone();
    assert!(request.empty_rescue.is_some());
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.rescue, Some(RescueState::Empty));
    assert!(export.receipts.iter().all(|r| r.output_id != "rescue"));
    // A staged bundle the lane tampered with is rebuilt, not presented again.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 1);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    assert_eq!(lab.host().rescues_made(), 1);
    std::fs::write(lab.host().disk("/work/outputs/rescue.bundle"), b"planted").unwrap();
    lab.advance(policy.poll_interval);
    assert_eq!(
        lab.host().rescues_made(),
        2,
        "a changed file is not the staged one"
    );
}

#[test]
fn losing_the_channel_store_loses_its_operations_with_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let op = operation_id(INC, 1);
    let auth = super::super::export::auth_from(
        &super::super::nodefiles::load::<super::super::nodefiles::Credential>(
            &lab.p.backend.store(),
            super::super::nodefiles::NODE_CREDENTIAL,
        )
        .expect("the node credential"),
    );
    assert_eq!(
        lab.p
            .backend
            .channel
            .export_status(&auth, &op)
            .unwrap()
            .status,
        ReceiptStatus::Exported
    );
    lab.p.backend.channel.lose_store();
    assert!(!lab.p.backend.channel.framed(&op));
    assert_eq!(
        lab.p
            .backend
            .channel
            .export_status(&auth, &op)
            .unwrap()
            .status,
        ReceiptStatus::Refused,
        "an id the store never saw reads refused with nothing held"
    );
}

// ---- a tick's durability (review blocker 2) ----

fn inbox_names(lab: &Lab) -> Vec<String> {
    lab.p.backend.store().list("inbox")
}

#[test]
fn a_stop_whose_effect_could_not_be_written_stays_in_the_inbox_for_the_next_fire() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let mut store = lab.p.backend.store();
    super::super::nodefiles::push_request(&mut store, &InboxRequest::Stop).unwrap();
    assert_eq!(inbox_names(&lab).len(), 1);
    lab.p.backend.faults.store_writes_before_failure = Some(0);
    lab.advance(policy.poll_interval);
    assert_eq!(
        lab.p.backend.last_tick.clone().unwrap().blocked,
        Some(Blocked::RowWriteFailed)
    );
    assert_eq!(
        inbox_names(&lab).len(),
        1,
        "the request was not removed before its effect was durable"
    );
    assert!(
        lab.node().teardown_start.is_none(),
        "and the effect did not land"
    );
    assert!(
        lab.p.backend.last_tick.clone().unwrap().next_fire >= lab.p.backend.node_clock.now(),
        "a tick that could not write still asks to fire again"
    );
    lab.advance(policy.poll_interval);
    assert!(inbox_names(&lab).is_empty());
    assert!(
        lab.node().teardown_start.is_some(),
        "the next fire applied it"
    );
}

#[test]
fn a_rejection_that_cannot_be_written_keeps_its_request() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    let mut store = lab.p.backend.store();
    // The lane has begun: a refusal is rejected, and the rejection is a durable record.
    super::super::nodefiles::push_request(&mut store, &InboxRequest::Refuse).unwrap();
    lab.p.backend.faults.store_writes_before_failure = Some(0);
    lab.advance(policy.poll_interval);
    assert_eq!(
        inbox_names(&lab).len(),
        1,
        "no record of the rejection: the request stays"
    );
    assert!(lab.p.backend.store().list("inbox/rejected").is_empty());
    lab.advance(policy.poll_interval);
    assert!(inbox_names(&lab).is_empty());
    assert_eq!(lab.p.backend.store().list("inbox/rejected").len(), 1);
}

#[test]
fn an_unreadable_request_is_kept_beside_the_rejections_and_never_dropped() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let mut store = lab.p.backend.store();
    store.write("inbox/00000099-stop.json", "{garbage").unwrap();
    lab.advance(policy.poll_interval);
    assert!(inbox_names(&lab).is_empty());
    assert_eq!(
        lab.p
            .backend
            .store()
            .read("inbox/rejected/00000099-stop.json.unreadable")
            .as_deref(),
        Some("{garbage")
    );
    assert!(lab.node().teardown_start.is_none(), "garbage is not a stop");
}

#[test]
fn request_numbers_are_not_reused_after_the_inbox_drains_and_a_rejection_is_never_overwritten() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    let mut store = lab.p.backend.store();
    super::super::nodefiles::push_request(&mut store, &InboxRequest::Refuse).unwrap();
    let first = inbox_names(&lab)[0].clone();
    lab.advance(policy.poll_interval);
    assert!(inbox_names(&lab).is_empty(), "drained");
    let rejected = lab
        .p
        .backend
        .store()
        .read(&format!("inbox/rejected/{first}"))
        .unwrap();
    let mut store = lab.p.backend.store();
    super::super::nodefiles::push_request(&mut store, &InboxRequest::Refuse).unwrap();
    let second = inbox_names(&lab)[0].clone();
    assert_ne!(first, second);
    assert!(second > first, "{second} follows {first}");
    lab.advance(policy.poll_interval);
    assert_eq!(
        lab.p
            .backend
            .store()
            .read(&format!("inbox/rejected/{first}"))
            .unwrap(),
        rejected,
        "the first rejection is intact"
    );
    assert_eq!(lab.p.backend.store().list("inbox/rejected").len(), 2);
}

#[test]
fn a_tick_whose_final_writes_fail_says_so() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.p.backend.faults.store_writes_before_failure = Some(0);
    lab.advance(policy.poll_interval);
    let tick = lab.p.backend.last_tick.clone().unwrap();
    assert_eq!(
        tick.blocked,
        Some(Blocked::RowWriteFailed),
        "the lease and row saves are checked"
    );
    assert!(tick.next_fire >= lab.p.backend.node_clock.now());
}

#[test]
fn a_sweep_whose_row_save_fails_deletes_nothing_and_the_next_fire_sweeps() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let policy = lab.policy();
    let swept_at = lab.node().contract_written_at + policy.sweep_after;
    let now = lab.p.backend.node_clock.now();
    lab.advance(swept_at - now - 1);
    assert!(
        lab.lane_bytes() > 0,
        "the lane's slot exists before the sweep"
    );
    assert!(!lab.node().swept);
    lab.p.backend.faults.store_writes_before_failure = Some(0);
    lab.advance(policy.poll_interval);
    assert!(!lab.node().swept, "the terminal flag did not land");
    assert!(
        lab.lane_bytes() > 0,
        "so nothing was deleted: the sweep is recorded before it acts"
    );
    lab.advance(2 * policy.poll_interval);
    assert!(lab.node().swept);
    assert_eq!(lab.lane_bytes(), 0);
}

#[test]
fn a_renewal_inside_the_warning_window_gets_its_own_warning_at_the_new_expiry() {
    let mut lab = Lab::new();
    lab.guarantee_hours(48);
    let est = lab.est();
    let policy = lab.policy();
    let warn_in = lab.lease().effective - policy.warn_lead - lab.p.backend.node_clock.now()
        + policy.poll_interval;
    lab.advance(warn_in);
    assert_eq!(lab.count(&Action::Warned), 1);
    let before = lab.lease();
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Renew {
                new_ours: before.ours + 6 * HOUR,
            },
        )
        .unwrap();
    lab.advance(policy.poll_interval);
    assert_eq!(lab.lease().effective, before.effective + 6 * HOUR);
    assert!(
        !lab.node().warned,
        "the new expiry has not been warned about"
    );
    let again = lab.lease().effective - policy.warn_lead - lab.p.backend.node_clock.now()
        + policy.poll_interval;
    lab.advance(again);
    assert_eq!(
        lab.count(&Action::Warned),
        2,
        "a second warning at the new expiry"
    );
}

#[test]
fn a_warning_that_could_not_be_written_is_tried_again() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.host().make_unwritable("/work/outputs/handoff.md");
    let warn_in = lab.lease().effective - policy.warn_lead - lab.p.backend.node_clock.now()
        + policy.poll_interval;
    lab.advance(warn_in);
    assert_eq!(lab.count(&Action::Warned), 0);
    assert!(!lab.node().warned);
}

#[test]
fn a_bundle_build_that_cannot_finish_is_abandoned_and_the_half_built_file_is_not_trusted() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 1);
    lab.p.backend.faults.bundle_takes = policy.quiesce + policy.export;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    assert_eq!(attempt.answer, AttemptAnswer::NotCalled);
    assert_eq!(attempt.reason.unwrap().kind, "step-timeout");
    assert_eq!(lab.host().abandoned(), 1);
    assert_eq!(lab.p.backend.channel.calls, 0);
    lab.p.backend.faults.bundle_takes = 0;
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_eq!(
        lab.node().sections.export.rescue,
        Some(RescueState::Present)
    );
}

// ---------- the four correctness items of the second review: durability, lease incarnation,
// unattributed rows, the pinned policy ----------

fn rewrite_contract_file(lab: &Lab, name: &str, from: &str, to: &str) {
    let text = lab.p.backend.store().read(name).expect("the file exists");
    assert!(text.contains(from), "{from:?} is in {name}");
    lab.p
        .backend
        .lane_writes_contract_file(name, &text.replace(from, to))
        .expect("an accident-only boundary does not prevent the write");
}

#[test]
fn the_declaration_pins_the_policy_and_the_reaper_runs_on_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let pinned = lab.policy();
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).expect("declaration");
    assert_eq!(
        declaration.policy, pinned,
        "the contract carries the policy"
    );
    assert_eq!(
        lab.row().policy_digest,
        declaration.policy.digest(),
        "the census row records the digest of what the contract pins"
    );
    // The coordinator's own copy of the numbers changes after establish. The node never reads
    // it: the warning comes at the pinned `warn_lead`, not at the new one.
    for copy in [&mut lab.p.policy, &mut lab.p.backend.policy] {
        copy.warn_lead = 60;
        copy.sweep_after = 1;
    }
    let early = lab.lease().effective
        - pinned.warn_lead
        - lab.p.backend.node_clock.now()
        - 2 * pinned.poll_interval;
    lab.advance(early);
    assert_eq!(
        lab.count(&Action::Warned),
        0,
        "not warned before the pinned lead"
    );
    lab.advance(4 * pinned.poll_interval);
    assert_eq!(
        lab.count(&Action::Warned),
        1,
        "warned at the pinned lead, whatever the coordinator's copy now says"
    );
    assert_eq!(lab.node().last_outcome, None);
}

#[test]
fn a_lane_that_never_began_is_swept_at_the_pinned_sweep_after_whatever_the_coordinator_now_says() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let pinned = lab.policy();
    for copy in [&mut lab.p.policy, &mut lab.p.backend.policy] {
        copy.sweep_after = 1;
    }
    lab.advance(pinned.sweep_after / 2);
    assert!(!lab.node().swept, "not before the pinned `sweep_after`");
    lab.advance(pinned.sweep_after / 2 + 3 * pinned.poll_interval);
    assert!(lab.node().swept, "and then at it");
}

#[test]
fn the_coordinators_own_waits_after_establish_are_the_pinned_ones() {
    let mut lab = Lab::new();
    let pinned = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    assert_eq!(
        lab.row().pinned_policy.as_ref(),
        Some(&pinned),
        "the row keeps what the contract pinned"
    );
    // The grace for a harvest put in flight when the node died.
    lab.p.backend.platform_expires();
    let first = lab.p.census_pass(INC).expect("row");
    assert!(!first.export_reconciliation.expect("a reading").finished);
    lab.p.policy.harvest_grace = 1;
    lab.p.backend.coord.advance(2);
    let early = lab.p.census_pass(INC).expect("row");
    assert!(
        !early.export_reconciliation.expect("a reading").finished,
        "two seconds is not the pinned grace, whatever the policy now says"
    );
    lab.p.backend.coord.advance(pinned.harvest_grace);
    let late = lab.p.census_pass(INC).expect("row");
    assert!(late.export_reconciliation.expect("a reading").finished);
    // How long `stop` waits for the node's typed outcome.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.p.backend.faults.reaper_dead = true;
    lab.p.policy.stop_wait = 0;
    lab.p.policy.poll_interval = 7;
    let before = lab.p.backend.coord.now();
    let _ = lab.p.stop(INC);
    let waited = lab.p.backend.coord.now() - before;
    let polls = pinned.stop_wait / pinned.poll_interval;
    assert_eq!(
        waited,
        (polls + 1) * pinned.poll_interval,
        "the pinned wait, in the pinned poll"
    );
}

#[test]
fn the_timer_period_is_the_pinned_poll_and_never_the_backends_own_copy_of_the_policy() {
    let mut lab = Lab::new();
    let pinned = lab.policy();
    lab.p.backend.policy.poll_interval = 7;
    let _ = lab.est();
    assert_eq!(
        lab.p.backend.timer_period(),
        Some(pinned.poll_interval),
        "the unit carries the contract's poll"
    );
    // With no declaration to read, a timer is not armed at all.
    let mut lab = Lab::new();
    lab.p.backend.policy.poll_interval = 7;
    lab.p.backend.faults.node_write_fails = true;
    assert!(lab.establish().is_err());
    assert_eq!(lab.p.backend.timer_period(), None);
}

#[test]
fn a_changed_pinned_policy_shows_as_tamper_against_the_anchor() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    // The same bytes written back change nothing.
    let same = lab.p.backend.store().read(DECLARATION).unwrap();
    lab.p
        .backend
        .lane_writes_contract_file(DECLARATION, &same)
        .unwrap();
    lab.p.backend.tick_now();
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    // One pinned number changed is a different contract.
    let warn = format!("\"warn_lead\": {}", lab.policy().warn_lead);
    rewrite_contract_file(&lab, DECLARATION, &warn, "\"warn_lead\": 1");
    lab.p.backend.tick_now();
    assert!(lab.p.census_pass(INC).unwrap().tamper);
}

#[test]
fn a_pinned_policy_whose_numbers_are_inconsistent_is_never_acted_on() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    rewrite_contract_file(
        &lab,
        DECLARATION,
        "\"export_calls_per_window\": 3",
        "\"export_calls_per_window\": 0",
    );
    to_teardown(&mut lab);
    lab.advance(6 * lab.policy().poll_interval);
    let outcome = lab.node().last_outcome.unwrap_or_default();
    assert!(outcome.starts_with("policy_invalid"), "{outcome}");
    for acted in [Action::Warned, Action::Quiesced, Action::Deleted] {
        assert_eq!(lab.count(&acted), 0, "{acted:?}");
    }
    assert!(!lab.host().frozen());
}

#[test]
fn the_lease_names_its_incarnation_and_the_grant_carries_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    assert_eq!(lab.lease().incarnation, INC);
    assert_eq!(
        lab.row().lease.as_ref().map(|l| l.incarnation.as_str()),
        Some(INC)
    );
    // A renewal and a clock revision keep it.
    let est_lease = lab.lease();
    let renewed = est_lease
        .renew(
            lab.p.backend.node_clock.now(),
            est_lease.ours - 60,
            &lab.policy(),
        )
        .unwrap();
    assert_eq!(renewed.incarnation, INC);
}

#[test]
fn a_lease_file_naming_another_incarnation_never_starts_a_teardown() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.lane_works();
    // A lease left in the directory by an earlier incarnation, or planted, with an expiry that
    // has already passed.
    let mut stale = lab.lease();
    stale.incarnation = "an-earlier-incarnation".to_owned();
    stale.effective = lab.p.backend.node_clock.now() - 1;
    lab.p
        .backend
        .lane_writes_contract_file(LEASE, &serde_json::to_string_pretty(&stale).unwrap())
        .unwrap();
    lab.advance(4 * lab.policy().poll_interval);
    assert_eq!(lab.node().last_outcome.as_deref(), Some("foreign_lease"));
    for acted in [Action::Warned, Action::Quiesced, Action::Deleted] {
        assert_eq!(lab.count(&acted), 0, "{acted:?}");
    }
    assert!(!lab.host().frozen());
    assert!(lab.lane_bytes() > 0, "nothing was deleted");
}

#[test]
fn a_node_report_whose_lease_names_another_incarnation_is_not_merged() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    let before = lab.row().observation.node_revision;
    // What the node reports is read from its files; its lease file now names someone else.
    let mut foreign = lab.lease();
    foreign.incarnation = "someone-else".to_owned();
    lab.p
        .backend
        .lane_writes_contract_file(LEASE, &serde_json::to_string_pretty(&foreign).unwrap())
        .unwrap();
    let row = lab.p.census_pass(INC).unwrap();
    assert!(
        row.tamper,
        "files that are not this incarnation's are tamper"
    );
    assert_eq!(
        row.observation.node_revision, before,
        "and the report was not merged"
    );
}

#[test]
fn an_unattributed_row_counts_bytes_and_holds_no_reservation() {
    let policy = PlacementPolicy::proposal();
    let orphan = Row::unattributed("machine-0", "pool-0", "/lane/orphan", 4096, &policy, START);
    assert!(orphan.is_unattributed());
    assert_eq!(
        orphan.reservation,
        ReservationState::Unknown,
        "nothing was asked of the platform, so none is known to be held"
    );
    assert_eq!(orphan.reservation_id, None);
    assert_eq!(
        orphan.reservation_occupancy(),
        0,
        "it takes no cap slot for a reservation nobody holds"
    );
    assert_eq!(
        orphan.disk_occupancy(START, &policy),
        4096,
        "but its bytes still count on the disk axis"
    );
    assert!(
        orphan
            .ask(START + 100 * policy.doubt_budget, &policy)
            .is_none(),
        "no unknown platform answer is pending"
    );
    // A lane's own row, unknown or held, does take its slot.
    let mut lab = Lab::new();
    let _ = lab.est();
    let own = lab.row();
    assert!(!own.is_unattributed());
    assert_eq!(own.reservation_occupancy(), 1);
}

#[test]
fn an_unattributed_row_starts_no_doubt_clock_and_a_node_report_cannot_make_a_lane_one() {
    let policy = PlacementPolicy::proposal();
    let mut orphan = Row::unattributed("machine-0", "pool-0", "/lane/orphan", 4096, &policy, START);
    // Whatever the platform is asked and however it answers, there is nothing to doubt.
    orphan.record_platform(ReservationState::Unknown, START + 1);
    orphan.record_platform(ReservationState::Unknown, START + 10 * policy.doubt_budget);
    assert_eq!(
        orphan.doubt_since, None,
        "no clock for a reservation nobody holds"
    );
    assert!(orphan
        .ask(START + 100 * policy.doubt_budget, &policy)
        .is_none());
    assert_eq!(
        orphan.disk_occupancy(START, &policy),
        4096,
        "its bytes still count"
    );
    // A lane's own row keeps its slot however its allocations read: it is a lane by what it was
    // established as, not by what a later report says of its paths.
    let mut lab = Lab::new();
    let _ = lab.est();
    let mut own = lab.row();
    for allocation in &mut own.allocations {
        allocation.attribution = Attribution::Unattributed;
    }
    assert!(!own.is_unattributed());
    assert_eq!(
        own.reservation_occupancy(),
        1,
        "still a held reservation of ours"
    );
    own.lease = None; // with no lease known, the clock starts at once
    own.record_platform(ReservationState::Unknown, START);
    assert!(own.doubt_since.is_some(), "and its doubt clock runs");
}

#[test]
fn every_durable_write_of_a_lifecycle_is_forced_file_then_name_then_directory() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    assert!(
        !lab.p.backend.sync_log.events().is_empty(),
        "creating the contract wrote through the store"
    );
    // A request that the reaper applies, so the log has an inbox file that is created and then
    // consumed: shortening the lease is always granted.
    let first_ours = lab.lease().ours;
    let mark = lab.p.backend.sync_log.events().len();
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Renew {
                new_ours: first_ours - 60,
            },
        )
        .unwrap();
    lab.advance(policy.poll_interval);
    assert_eq!(
        lab.lease().ours,
        first_ours - 60,
        "the request was applied and not rejected"
    );
    let applied = lab.p.backend.sync_log.events()[mark..].to_vec();
    let lease_written = applied
        .iter()
        .position(|e| e.starts_with("rename ") && e.ends_with("lease.json"))
        .expect("the lease was written for this request");
    let consumed = applied
        .iter()
        .position(|e| e.starts_with("unlink ") && e.ends_with("-renew.json"))
        .expect("this request was consumed");
    assert!(
        lease_written < consumed,
        "the request is removed only after the lease it changed is named"
    );
    assert!(
        applied[lease_written..consumed]
            .iter()
            .any(|e| e.starts_with("dir ")),
        "and the directory is forced in between"
    );
    to_teardown(&mut lab);
    lab.advance(40 * policy.poll_interval);
    assert_eq!(
        lab.count(&Action::Verified),
        1,
        "the lifecycle ran to the end"
    );
    let events = lab.p.backend.sync_log.events();
    assert_eq!(
        lab.p.backend.sync_log.first_break(),
        None,
        "every write is a forced file, its name, then its directory"
    );
    let kinds = |word: &str| events.iter().filter(|e| e.starts_with(word)).count();
    assert!(kinds("rename ") >= 8 && kinds("link ") >= 1 && kinds("unlink ") >= 1);
}

// ---------- the chain, the partial rows and the clocks, name by name ----------

#[test]
fn a_bundle_past_the_deadline_is_not_refused_by_the_door_and_the_reaper_checks_the_whole_chain_itself(
) {
    use super::super::export::chain_ok;
    let policy = PlacementPolicy::proposal();
    let (t0, deadline) = (10_000, 10_000 + policy.quiesce + policy.export);
    let last_ok = deadline - policy.min_export_window;
    // The chain is window_start <= quiesced <= captured <= at <= deadline, with room to call.
    assert_eq!(chain_ok(t0, t0, t0, t0, deadline, &policy), Ok(()));
    assert_eq!(
        chain_ok(t0, t0 + 5, t0 + 9, last_ok, deadline, &policy),
        Ok(())
    );
    assert_eq!(
        chain_ok(t0, t0 - 1, t0, t0, deadline, &policy),
        Err("clock-step"),
        "quiesced before the window began"
    );
    assert_eq!(
        chain_ok(t0, t0 + 5, t0 + 4, t0 + 9, deadline, &policy),
        Err("clock-step"),
        "captured before it was quiesced"
    );
    assert_eq!(
        chain_ok(t0, t0, t0 + 5, t0 + 4, deadline, &policy),
        Err("clock-step"),
        "captured after the reading the call is made on"
    );
    assert_eq!(
        chain_ok(t0, t0, t0, last_ok + 1, deadline, &policy),
        Err("window-spent"),
        "too little of the window left to call"
    );
    assert_eq!(
        chain_ok(t0, t0, t0, deadline + 1, deadline, &policy),
        Err("window-spent"),
        "past the deadline"
    );
    // Through the reaper: quiescing in a wall clock that stepped back is a clock-step, and the
    // door is never asked.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.freeze_wall_step = -50;
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::NotCalled);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "clock-step"
    );
    assert_eq!(lab.p.backend.channel.calls, 0);
    // A bundle the reaper cannot build is not presented: the door is asked with the requirement
    // unmet and refuses, which keeps the lane.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 2);
    lab.host().make_bundle_fail(true);
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_ne!(export.state, ExportState::Exported);
    assert_ne!(export.rescue, Some(RescueState::Present));
    assert!(
        export.remaining.iter().any(|r| r.name == "rescue-missing"),
        "the unbuilt bundle is refused, and the lane stays"
    );
    assert!(lab.lane_bytes() > 0);
}

#[test]
fn a_clean_lane_with_a_local_only_output_is_a_partial_and_never_deletes() {
    let mut lab = Lab::new();
    // A configuration preflight would refuse, reached with that check off: the receipt check is
    // the second line of defence.
    lab.p.checks = Checks::without(Check::OutputsDestination);
    lab.p.backend.set_channel_config(ChannelConfig {
        cold_home: ColdHome::Local {
            cold_root: "/cold".to_owned(),
        },
        manifold_client: false,
    });
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    to_teardown(&mut lab);
    lab.advance(2 * lab.policy().poll_interval);
    // Before H: the state is Partial (not Stranded, not Exported), the clean lane's rescue is
    // proven empty, and nothing was deleted.
    assert!(lab.p.backend.node_clock.now() < lab.lease().horizon());
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Partial);
    assert_eq!(export.rescue, Some(RescueState::Empty));
    assert!(export
        .remaining
        .iter()
        .any(|r| r.name == "destination-on-node"));
    assert!(export.receipts.is_empty());
    assert_eq!(lab.node().sections.teardown_disk, DiskState::NotStarted);
    assert!(lab.lane_bytes() > 0);
}

#[test]
fn a_missing_name_or_a_differing_hash_is_a_partial_with_its_detail() {
    // A missing name: the file is not there, and the entry says which path.
    let mut lab = Lab::new();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Partial);
    let missing = export
        .remaining
        .iter()
        .find(|r| r.name == "output-missing")
        .expect("the missing file is named");
    assert_eq!(missing.output_id.as_deref(), Some("evidence"));
    assert_eq!(missing.detail, "outputs/result.txt");
    // A channel that leaves an output out of both lists: the reaper's own check names it.
    let mut lab = Lab::new();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    lab.p.backend.channel.omit.insert("evidence".to_owned());
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        export.state,
        ExportState::Partial,
        "an answer the channel called exported is demoted by the check"
    );
    let omitted = export
        .remaining
        .iter()
        .find(|r| r.name == "receipt-missing")
        .expect("receipt-missing");
    assert_eq!(omitted.output_id.as_deref(), Some("evidence"));
    assert_eq!(omitted.detail, "in neither list");
    assert!(export.receipts.iter().all(|r| r.output_id != "evidence"));
    // A differing hash: the entry carries both hashes it compared.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.lie_hash = true;
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    let mismatch = export
        .remaining
        .iter()
        .find(|r| r.name == "receipt-mismatch")
        .expect("receipt-mismatch");
    assert!(mismatch.output_id.is_some(), "it names the output");
    assert!(
        mismatch.detail.starts_with("receipt lie-") && mismatch.detail.contains("manifest Some("),
        "{}",
        mismatch.detail
    );
}

#[test]
fn a_partial_answers_on_node_entry_is_never_added_to_receipts() {
    let mut lab = Lab::new();
    lab.p.checks = Checks::without(Check::OutputsDestination);
    lab.p.backend.set_channel_config(ChannelConfig {
        cold_home: ColdHome::Local {
            cold_root: "/cold".to_owned(),
        },
        manifold_client: false,
    });
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    // The channel takes the first output (onto the node's own disk) and then stops: a Partial
    // that mixes a refused entry with an on-node one.
    lab.p.backend.channel.stop_after = Some(1);
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        export.attempts.last().unwrap().answer,
        AttemptAnswer::Partial
    );
    let names: BTreeSet<&str> = export.remaining.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains("channel-stopped"), "{names:?}");
    assert!(names.contains("destination-on-node"), "{names:?}");
    assert!(
        export.receipts.is_empty(),
        "the on-node entry was not added"
    );
}

#[test]
fn a_continuation_never_captures_again_and_every_attempts_deadline_is_its_own_windows() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // Time passes inside each step, so a re-capture or a stale deadline could not hide behind
    // equal readings. Four calls come back spent: the first window makes three (the call limit),
    // the second makes one more and the continuation that exports.
    lab.p.backend.faults.quiesce_takes = 3;
    lab.p.backend.faults.capture_takes = 7;
    lab.p.backend.channel.export_takes = 5;
    lab.p.backend.channel.force_spent = 4;
    to_teardown(&mut lab);
    lab.advance(3 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    let attempts = &export.attempts;
    assert_eq!(attempts.len(), 5);
    assert_eq!(
        (lab.host().freezes(), lab.host().captures()),
        (2, 2),
        "one freeze and one capture per window, none per continuation"
    );
    let windows = [&attempts[0..3], &attempts[3..5]];
    for window in windows {
        let first = &window[0];
        assert_eq!(
            first.deadline,
            first.window_start + policy.quiesce + policy.export
        );
        assert_eq!(
            first.captured_at.unwrap() - first.quiesced_at.unwrap(),
            7,
            "the capture took its time"
        );
        for (i, attempt) in window.iter().enumerate() {
            assert_eq!(attempt.window_start, first.window_start);
            assert_eq!(
                attempt.deadline, first.deadline,
                "a continuation keeps its window's deadline"
            );
            assert_eq!(attempt.quiesced_at, first.quiesced_at);
            assert_eq!(
                attempt.captured_at, first.captured_at,
                "a continuation reuses the capture"
            );
            assert_eq!(
                attempt.at.unwrap(),
                first.at.unwrap() + 5 * i as i64,
                "each call is made on a fresh reading, after the one before it"
            );
        }
    }
    assert!(
        attempts[3].window_start > attempts[0].window_start,
        "the second window has its own t0"
    );
    assert_eq!(
        attempts[3].deadline,
        attempts[3].window_start + policy.quiesce + policy.export
    );
}

/// Move both clocks together without running the reaper.
fn move_clocks(lab: &mut Lab, secs: Secs) {
    lab.p.backend.coord.advance(secs);
    lab.p.backend.node_clock.advance(secs);
}

/// What the window in the fire at the horizon is made to do.
#[derive(Clone, Copy, PartialEq)]
enum HorizonWindow {
    /// The door refuses it: W1, W1b and the refused answer's own write.
    Refused,
    /// The fire before it died inside a window that a spent answer had left open, so the fire at
    /// the horizon begins with W0 closing that window and goes on to open its own (refused).
    LeftoverThenRefused,
    /// The door answers spent and the monotonic clock has run too far for a continuation: W1,
    /// W1b, W2 and then W2w, which closes the window without an attempt.
    SpentThenW2w,
}

/// The single fire at the horizon, with `writes` durable writes allowed in it.
fn fire_at_the_horizon_with(
    writes: usize,
    mode: HorizonWindow,
) -> (Lab, super::super::reaper::TickReport) {
    let leftover = mode == HorizonWindow::LeftoverThenRefused;
    let mut lab = Lab::new();
    // A window is due on every fire, the one at the horizon included, so the fire has writes
    // of its own before step (6).
    lab.p.policy.stranded_retry = lab.p.policy.poll_interval;
    let _ = lab.est();
    lab.lane_works();
    let horizon = if leftover {
        // The fire before the horizon: W1, W1b and W2 land on a spent answer, and the
        // continuation's own W1b does not.
        let poll = lab.policy().poll_interval;
        let horizon = refuse_until_before_horizon(&mut lab, 2 * poll);
        lab.p.backend.channel.refuse_all = None;
        lab.p.backend.channel.force_spent = 1;
        lab.p.backend.faults.store_writes_before_failure = Some(3);
        lab.p.backend.tick_now();
        lab.p.backend.channel.refuse_all = Some("down".to_owned());
        assert_eq!(
            lab.node()
                .sections
                .export
                .window
                .as_ref()
                .map(|w| w.closed_as),
            Some(None),
            "a window is left open behind the spent answer"
        );
        horizon
    } else {
        refuse_until_before_horizon(&mut lab, 1)
    };
    if mode == HorizonWindow::SpentThenW2w {
        let policy = lab.policy();
        lab.p.backend.channel.refuse_all = None;
        lab.p.backend.channel.force_spent = 1;
        lab.p.backend.channel.export_takes =
            policy.quiesce + policy.export - policy.min_export_window + 1;
        lab.p.backend.channel.clocks = vec![lab.p.backend.mono.clone()];
    }
    let now = lab.p.backend.node_clock.now();
    move_clocks(&mut lab, horizon - now);
    lab.p.backend.faults.store_writes_before_failure = Some(writes);
    let report = lab.p.backend.tick_now();
    (lab, report)
}

#[test]
fn a_failed_write_ends_the_tick_before_step_6() {
    // Step (6) marks the incarnation stranded, then the row and the lease are saved. Allow 0, 1,
    // 2, ... durable writes in the fire that reaches the horizon, with a window due in it. A
    // failed write before step 6 stops the tick short of it; a failed final save leaves the label
    // in memory and off the disk; the label is on the disk only when every write succeeded.
    // Three fires at the horizon: one whose window the door refuses (W1, W1b and the refused
    // answer's write), one that begins with W0 closing a window the fire before it died in, and
    // one whose window is answered spent with no time left for a continuation, so that W2 and
    // W2w are among the writes.
    for mode in [
        HorizonWindow::Refused,
        HorizonWindow::LeftoverThenRefused,
        HorizonWindow::SpentThenW2w,
    ] {
        let (mut before_six, mut final_save, mut whole) = (Vec::new(), Vec::new(), Vec::new());
        for writes in 0..24 {
            let (lab, report) = fire_at_the_horizon_with(writes, mode);
            let on_disk = lab.node().sections.export.state == ExportState::Stranded;
            let ran_step_six = report.actions.contains(&Action::Stranded);
            match (
                report.blocked == Some(Blocked::RowWriteFailed),
                ran_step_six,
            ) {
                (true, false) => {
                    assert!(!on_disk, "{writes} writes");
                    before_six.push(writes);
                }
                (true, true) => {
                    assert!(!on_disk, "{writes} writes: the label reached the disk");
                    final_save.push(writes);
                }
                (false, true) => {
                    assert!(on_disk, "{writes} writes were enough");
                    if mode == HorizonWindow::SpentThenW2w {
                        assert_eq!(
                            lab.node()
                                .sections
                                .export
                                .window
                                .as_ref()
                                .and_then(|w| w.closed_as),
                            Some(ClosedAs::Spent),
                            "{writes} writes: W2w closed the window before step 6"
                        );
                    }
                    if mode == HorizonWindow::LeftoverThenRefused {
                        // W0 came first: it closed the window left open, then the fire opened
                        // its own.
                        let closed = report
                            .actions
                            .iter()
                            .position(|a| matches!(a, Action::WindowClosed(_)))
                            .expect("W0 closed the leftover window");
                        let opened = report
                            .actions
                            .iter()
                            .position(|a| matches!(a, Action::AttemptOpened(_)))
                            .expect("and a window opened");
                        assert!(closed < opened, "{:?}", report.actions);
                    }
                    whole.push(writes);
                }
                (false, false) => panic!("{writes} writes: neither blocked nor stranded"),
            }
        }
        assert!(
            before_six.len() >= 3,
            "writes before step 6: {before_six:?}"
        );
        assert!(!final_save.is_empty() && !whole.is_empty());
        // The three ranges are consecutive: failing earlier never lets a later step run.
        let all: Vec<usize> = before_six
            .iter()
            .chain(&final_save)
            .chain(&whole)
            .copied()
            .collect();
        assert!(all.windows(2).all(|w| w[0] < w[1]), "{all:?}");
    }
}

#[test]
fn a_failed_write_anywhere_in_a_teardown_never_deletes_before_exported_is_durable() {
    // W0, W1, W1b, W2, W2w, W3 and W4 all fall in the first teardown fires: fail the Nth durable
    // write for every N and look at what is on the disk afterwards.
    let mut saw_blocked = 0;
    let mut saw_complete = 0;
    for writes in 0..40 {
        let mut lab = Lab::new();
        let policy = lab.policy();
        let _ = lab.est();
        lab.lane_works();
        to_teardown(&mut lab);
        move_clocks(&mut lab, 1);
        lab.p.backend.faults.store_writes_before_failure = Some(writes);
        let report = lab.p.backend.tick_now();
        let node = lab.node();
        let deleted =
            lab.lane_bytes() == 0 || node.sections.teardown_disk == DiskState::DeletedVerified;
        assert!(
            !deleted || node.sections.export.state == ExportState::Exported,
            "{writes} writes: the lane was deleted with the export at {:?}",
            node.sections.export.state
        );
        if report.blocked == Some(Blocked::RowWriteFailed) {
            saw_blocked += 1;
        } else {
            saw_complete += 1;
        }
        // A fire with a healthy disk picks up wherever the failed one stopped and finishes.
        lab.advance(8 * policy.poll_interval);
        assert_eq!(
            lab.node().sections.teardown_disk,
            DiskState::DeletedVerified,
            "{writes} writes: the next fires finish the teardown"
        );
        assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    }
    assert!(
        saw_blocked > 5 && saw_complete > 0,
        "{saw_blocked} {saw_complete}"
    );
}

#[test]
fn reconciliation_applies_to_every_row_that_may_have_armed_a_reaper_and_a_copy_proves_teardown_began(
) {
    use super::super::census::Reconciliation;
    fn gone_reading(lab: &mut Lab) -> Reconciliation {
        lab.p.backend.platform_expires();
        let row = lab.p.census_pass(INC).expect("the row");
        assert!(row.tombstoned_at.is_some());
        row.export_reconciliation.expect("a reading was taken")
    }
    // A row whose arming never started is not applicable.
    let mut lab = Lab::new();
    lab.p.backend.crash_at("write_contract", Point::Before);
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::WriteContract, Reason::Crashed)
    );
    assert_eq!(
        gone_reading(&mut lab).channel_holds,
        ChannelHolds::NotApplicable,
        "arming never started"
    );
    // The coordinator died right after the reaper started: it does not know whether it armed.
    let mut lab = Lab::new();
    lab.p.backend.crash_at("start_reaper", Point::After);
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::StartReaper, Reason::Crashed)
    );
    let reading = gone_reading(&mut lab);
    assert_ne!(reading.channel_holds, ChannelHolds::NotApplicable);
    assert_eq!(reading.source, Some(ReconSource::NoHarvest));
    // The same row after the reaper swept it: it still gets a reading, and nothing is lost, so
    // no ask.
    let mut lab = Lab::new();
    lab.p.backend.crash_at("start_reaper", Point::After);
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::StartReaper, Reason::Crashed)
    );
    lab.advance(lab.policy().sweep_after + 3 * lab.policy().poll_interval);
    assert!(lab.p.census_pass(INC).unwrap().swept);
    let reading = gone_reading(&mut lab);
    assert_ne!(reading.channel_holds, ChannelHolds::NotApplicable);
    assert!(!reading.ask, "a swept incarnation never exported");
    // A refused one, the same.
    let mut lab = Lab::new();
    lab.p.backend.crash_at("start_reaper", Point::After);
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::StartReaper, Reason::Crashed)
    );
    let node = lab.node_handle();
    lab.p
        .backend
        .request(&node, &InboxRequest::Refuse)
        .expect("the request is queued");
    lab.advance(2 * lab.policy().poll_interval);
    assert!(lab.p.census_pass(INC).unwrap().refused);
    let reading = gone_reading(&mut lab);
    assert_ne!(reading.channel_holds, ChannelHolds::NotApplicable);
    assert!(!reading.ask);
}

// ---------- the ask counters: every close, every reset ----------

fn close_a_window(
    row: &mut super::super::nodefiles::NodeRow,
    closed: ClosedAs,
    kind: Option<&str>,
    policy: &PlacementPolicy,
) -> Vec<Action> {
    use super::super::export::{close_window, Attempt, AttemptReason, Window};
    use super::super::reaper::TickReport;
    let export = &mut row.sections.export;
    let n = export.n + 1;
    export.n = n;
    export.attempts.push(Attempt {
        n,
        operation_id: operation_id(INC, n),
        window_start: 0,
        quiesced_at: None,
        captured_at: None,
        at: None,
        deadline: 0,
        evidence: None,
        answer: AttemptAnswer::Partial,
        reason: kind.map(|kind| AttemptReason {
            kind: kind.to_owned(),
            detail: None,
        }),
    });
    export.window = Some(Window {
        first_n: n,
        last_n: n,
        calls: 1,
        start: 0,
        closed_as: None,
    });
    let mut report = TickReport::default();
    close_window(row, closed, policy, &mut report);
    report.actions
}

#[test]
fn window_close_updates_the_ask_counters_once_per_window_and_resets_as_stated() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let policy = lab.policy();
    let mut row = lab.node();
    // After each close: (spent windows, refusal reason, refusal count).
    type Step = (
        ClosedAs,
        Option<&'static str>,
        u32,
        Option<&'static str>,
        u32,
    );
    // Only reasons production can produce: a reason is the name of a request-level refusal (an
    // entry's own refusal, such as a quota, carries none), `channel-error` of an in-doubt window,
    // and the not-called reasons the reaper names itself.
    let table: Vec<Step> = vec![
        (ClosedAs::Spent, None, 1, None, 0),
        (ClosedAs::Spent, None, 2, None, 0),
        // A window that closes anything but spent resets the spent counter.
        (
            ClosedAs::Partial,
            Some("rescue-missing"),
            0,
            Some("rescue-missing"),
            1,
        ),
        (
            ClosedAs::Partial,
            Some("rescue-missing"),
            0,
            Some("rescue-missing"),
            2,
        ),
        // The same refusal counts on; another reason starts over at one.
        (
            ClosedAs::Refused,
            Some("slot-root-missing"),
            0,
            Some("slot-root-missing"),
            1,
        ),
        // An answer with no request-level refusal (only entries refused, or only some left out)
        // has no reason, and a window with no reason resets the counter, partial or refused.
        (ClosedAs::Refused, None, 0, None, 0),
        (
            ClosedAs::Partial,
            Some("rescue-missing"),
            0,
            Some("rescue-missing"),
            1,
        ),
        (ClosedAs::Partial, None, 0, None, 0),
        // A channel error counts as its own reason; any other in-doubt answer resets.
        (
            ClosedAs::InDoubt,
            Some("channel-error"),
            0,
            Some("channel-error"),
            1,
        ),
        (
            ClosedAs::InDoubt,
            Some("channel-error"),
            0,
            Some("channel-error"),
            2,
        ),
        (ClosedAs::InDoubt, Some("reaper-died"), 0, None, 0),
        // Both clock reasons feed one bucket; a stub write is another.
        (
            ClosedAs::NotCalled,
            Some("clock-bound"),
            0,
            Some("clock"),
            1,
        ),
        (ClosedAs::NotCalled, Some("clock-step"), 0, Some("clock"), 2),
        (ClosedAs::NotCalled, Some("stub-write"), 0, Some("stub"), 1),
        // A not-called window for any other reason resets, and so does an exported one.
        (ClosedAs::NotCalled, Some("step-timeout"), 0, None, 0),
        (
            ClosedAs::Partial,
            Some("rescue-missing"),
            0,
            Some("rescue-missing"),
            1,
        ),
        (ClosedAs::Exported, None, 0, None, 0),
        // A spent window leaves the refusal counter reset, too.
        (
            ClosedAs::Partial,
            Some("rescue-missing"),
            0,
            Some("rescue-missing"),
            1,
        ),
        (ClosedAs::Spent, None, 1, None, 0),
    ];
    for (i, (closed, kind, spent, reason, count)) in table.iter().enumerate() {
        close_a_window(&mut row, *closed, *kind, &policy);
        let asks = &row.sections.export.asks;
        assert_eq!(
            (
                asks.spent.windows,
                asks.refusal.reason.as_deref(),
                asks.refusal.count
            ),
            (*spent, *reason, *count),
            "step {i}: {closed:?} {kind:?}"
        );
    }
    // The spent ask is raised once, at the threshold, and an exported window clears it.
    let mut row = lab.node();
    let mut raised = Vec::new();
    for i in 1..=policy.spent_ask_after + 2 {
        let actions = close_a_window(&mut row, ClosedAs::Spent, None, &policy);
        if actions.contains(&Action::Ask("spent".to_owned())) {
            raised.push(i);
        }
    }
    assert_eq!(raised, vec![policy.spent_ask_after], "once");
    assert!(row.sections.export.asks.spent.raised);
    close_a_window(&mut row, ClosedAs::Exported, None, &policy);
    assert!(!row.sections.export.asks.spent.raised);
    assert_eq!(row.sections.export.asks.spent.windows, 0);
    // A refusal ask is raised once per reason: a run of one reason, then a run of another.
    let mut row = lab.node();
    let mut asks = Vec::new();
    for reason in ["a", "b"] {
        for _ in 0..policy.refusal_ask_after + 2 {
            for action in close_a_window(&mut row, ClosedAs::Partial, Some(reason), &policy) {
                if let Action::Ask(what) = action {
                    asks.push(what);
                }
            }
        }
    }
    assert_eq!(asks, vec!["refusal:a".to_owned(), "refusal:b".to_owned()]);
}

#[test]
fn the_refusal_counter_changes_reason_and_clock_bound_feeds_it() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // A request-level refusal, window after window: the bundle cannot be built.
    dirty(&lab, 1);
    lab.host().make_bundle_fail(true);
    to_teardown(&mut lab);
    lab.advance(3 * policy.poll_interval);
    let asks = lab.node().sections.export.asks;
    assert_eq!(asks.refusal.reason.as_deref(), Some("rescue-missing"));
    let before = asks.refusal.count;
    assert!(before >= 3);
    // The channel's clock drifts out of the bound too: a different reason, so the count starts
    // again from one and its own ask is still to come. (The bundle is fine again, so the only
    // thing refusing is the clock.)
    lab.host().make_bundle_fail(false);
    lab.p.backend.channel.skew = 301;
    lab.advance(policy.poll_interval);
    let asks = lab.node().sections.export.asks;
    assert_eq!(asks.refusal.reason.as_deref(), Some("clock"));
    assert_eq!(asks.refusal.count, 1);
    assert!(!asks.refusal.raised);
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.asks.refusal.count, 3);
    // The clock recovers and the window exports: the counter is back to nothing.
    lab.p.backend.channel.skew = 0;
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.asks.refusal.count, 0);
    assert_eq!(export.asks.refusal.reason, None);
}

// ---------- the traceability table is checked, not trusted ----------

/// The words between backticks in `text`, in order.
fn backticked(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// Every `#[test]` function in the module's own sources, by name, with the file it is in
/// (without `.rs`), and the names of those marked `#[ignore]`. The sources are read line by
/// line, so a `#[test]` inside a string (as in this helper) is not a test.
fn test_index() -> (BTreeMap<&'static str, Vec<&'static str>>, Vec<&'static str>) {
    const SOURCES: &[(&str, &str)] = &[
        ("adapter_tests", include_str!("adapter_tests.rs")),
        ("channel_tests", include_str!("channel_tests.rs")),
        ("export_tests", include_str!("export_tests.rs")),
        ("geometry", include_str!("geometry.rs")),
        ("harvest_tests", include_str!("harvest_tests.rs")),
        ("lease", include_str!("lease.rs")),
        ("reconcile_tests", include_str!("reconcile_tests.rs")),
        ("census", include_str!("census.rs")),
        ("store", include_str!("store.rs")),
        ("tests", include_str!("tests.rs")),
        ("trace_tests", include_str!("trace_tests.rs")),
    ];
    let mut names: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    let mut ignored = Vec::new();
    for (file, source) in SOURCES {
        // An attribute block is the run of `#[..]` and comment lines above a function, in any
        // order: an `#[ignore]` above `#[test]` skips it as surely as one below.
        let (mut test, mut skipped) = (false, false);
        for line in source.lines().map(str::trim) {
            if line == "#[test]" {
                test = true;
            } else if line.starts_with("#[ignore") {
                skipped = true;
            } else if line.starts_with("#[") || line.starts_with("//") {
                // another attribute, or a comment, in the same block
            } else {
                let declared = line.strip_prefix("pub(crate) ").unwrap_or(line);
                if let Some(rest) = declared.strip_prefix("fn ").filter(|_| test) {
                    let name = rest.split('(').next().unwrap_or("").trim();
                    if !name.is_empty() {
                        if skipped {
                            ignored.push(name);
                        } else {
                            names.entry(name).or_default().push(*file);
                        }
                    }
                }
                (test, skipped) = (false, false);
            }
        }
    }
    (names, ignored)
}

/// The design and its section 13 table, read from the source tree's `ai_docs/plans/`, which is
/// outside this crate. They are read at run time and not with `include_str!`: a packaged crate
/// carries neither, and a compile-time read breaks its smoke build. In the source tree (told by
/// the repository's validator two directories up) they must be there, so a moved or renamed
/// document fails the check; in a package the check has nothing to read and says so.
fn plans_documents() -> Option<(String, String)> {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let plans = manifest.join("../../ai_docs/plans");
    if !plans.is_dir() {
        assert!(
            !manifest.join("../../scripts/validate.py").exists(),
            "the source tree has no {}",
            plans.display()
        );
        eprintln!(
            "the section 13 check reads the design from the source tree; this package has none"
        );
        return None;
    }
    let read = |name: &str| {
        std::fs::read_to_string(plans.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
    };
    Some((
        read("2026-12-28-remote-lane-placement-section13-trace.md"),
        read("2026-12-28-remote-lane-placement.md"),
    ))
}

#[test]
fn the_section13_table_names_every_design_name_and_cites_only_real_tests() {
    let Some((table, design_text)) = plans_documents() else {
        return;
    };
    // The design's own list: the proof-plan table of section 13.
    let from = design_text
        .find("| Group | Tests (each named for what it proves) |")
        .expect("the proof plan table");
    let to = design_text
        .find("The fake cannot prove kernel quota enforcement")
        .expect("the paragraph after it");
    let mut design: Vec<&str> = Vec::new();
    for word in backticked(&design_text[from..to]) {
        let name_like = word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if name_like && word.contains('_') && !design.contains(&word) {
            design.push(word);
        }
    }
    assert!(
        design.len() > 200,
        "the design lists {} names",
        design.len()
    );

    let (tests, ignored) = test_index();
    assert!(
        ignored.is_empty(),
        "ignored tests prove nothing: {ignored:?}"
    );
    let limits: BTreeSet<&str> = table
        .lines()
        .filter_map(|line| line.strip_prefix("- **L"))
        .filter_map(|rest| rest.split(',').next())
        .collect();
    assert!(!limits.is_empty(), "the named limits are defined");

    let mut seen: Vec<&str> = Vec::new();
    for line in table.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        // `| n | name | status | tests | limit |` has an empty cell at each end.
        if cells.len() != 7 || cells[1].parse::<u32>().is_err() {
            continue;
        }
        let (name, status, cited, limit) = (backticked(cells[2]), cells[3], cells[4], cells[5]);
        assert_eq!(name.len(), 1, "{line}");
        let name = name[0];
        assert!(!seen.contains(&name), "{name} is in the table twice");
        seen.push(name);
        let names_cited = backticked(cited);
        assert!(!names_cited.is_empty(), "{name} cites no test");
        // Each citation is `name` (file), and the file is the one the test is in.
        for part in cited.split("), ") {
            let (test, file) = part
                .trim_start_matches('`')
                .split_once("` (")
                .unwrap_or_else(|| panic!("{name}: a citation is `test` (file): {part}"));
            let file = file.trim_end_matches(')');
            assert!(
                tests.get(test).is_some_and(|files| files.contains(&file)),
                "{name} cites {test} in {file}, where there is no test of that name"
            );
        }
        match status {
            // The test of exactly the name comes first; companions that carry clauses its
            // body does not may follow.
            "verbatim" => assert_eq!(names_cited[0], name, "a verbatim row cites itself first"),
            "mapped" => assert!(
                !names_cited.contains(&name) || names_cited.len() > 1,
                "{name}"
            ),
            other => panic!("{name}: unknown status {other}"),
        }
        if status == "verbatim" {
            assert!(tests.contains_key(name), "{name} is claimed verbatim");
        }
        if !limit.is_empty() {
            assert!(
                limits.contains(limit.trim_start_matches('L')),
                "{name} names the limit {limit}, which is not defined"
            );
        }
    }
    assert_eq!(seen, design, "the table follows the design's order");
    let missing: Vec<&&str> = design.iter().filter(|n| !seen.contains(n)).collect();
    assert!(
        missing.is_empty(),
        "design names the table lacks: {missing:?}"
    );
    let extra: Vec<&&str> = seen.iter().filter(|n| !design.contains(n)).collect();
    assert!(
        extra.is_empty(),
        "table rows the design does not list: {extra:?}"
    );
}

// ---------- the edges: absent evidence, failed writes ending the tick, a lease that will not read ----------

#[test]
fn a_missing_checkout_never_launders_a_planted_rescue() {
    use super::super::host::NodeHost;
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    // The checkout is gone, so nothing can be proven empty or built, and a file the lane planted
    // where the rescue bundle goes is not one the reaper made.
    lab.host().remove_tree(CHECKOUT).expect("the checkout goes");
    lab.host().write_file("/work/outputs/rescue.bundle", 64);
    to_teardown(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_ne!(export.state, ExportState::Exported);
    assert!(
        export.remaining.iter().any(|r| r.name == "rescue-missing"),
        "the door found neither a bundle nor a proof: {:?}",
        export.remaining
    );
    assert!(
        !lab.host().disk("/work/outputs/rescue.bundle").exists(),
        "the planted file was cleared"
    );
    assert_ne!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
    assert!(lab.lane_bytes() > 0, "nothing was deleted");
}

#[test]
fn a_manifest_that_does_not_list_the_declared_lane_roots_is_never_acted_on() {
    use super::super::nodefiles::{Manifest, MANIFEST};
    type Change = Box<dyn Fn(&mut Manifest)>;
    let cases: Vec<(&str, Change)> = vec![
        ("an empty manifest", Box::new(|m| m.entries.clear())),
        ("a root left out", Box::new(|m| drop(m.entries.pop()))),
        (
            "a root that is not the lane's",
            Box::new(|m| m.entries[0].path = "/somewhere/else".to_owned()),
        ),
        (
            "an adopted flag changed",
            Box::new(|m| m.entries[0].adopted = !m.entries[0].adopted),
        ),
    ];
    for (name, change) in cases {
        let mut lab = Lab::new();
        lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
        let _ = lab.est();
        lab.lane_works();
        let mut manifest: Manifest = load(&lab.p.backend.store(), MANIFEST).expect("manifest");
        change(&mut manifest);
        lab.p
            .backend
            .lane_writes_contract_file(MANIFEST, &serde_json::to_string_pretty(&manifest).unwrap())
            .unwrap();
        to_teardown(&mut lab);
        lab.advance(6 * lab.policy().poll_interval);
        assert_eq!(
            lab.node().last_outcome.as_deref(),
            Some("manifest_inconsistent"),
            "{name}"
        );
        for acted in [Action::Quiesced, Action::Deleted, Action::Verified] {
            assert_eq!(lab.count(&acted), 0, "{name}: {acted:?}");
        }
        assert!(lab.lane_bytes() > 0, "{name}: nothing was deleted");
        assert_ne!(
            lab.node().sections.teardown_disk,
            DiskState::DeletedVerified,
            "{name}: a vacuous verify"
        );
        assert!(
            lab.p.census_pass(INC).unwrap().tamper,
            "{name}: the anchor shows it"
        );
    }
}

#[test]
fn a_rejection_that_cannot_be_written_ends_the_tick_before_anything_is_deleted() {
    let mut lab = Lab::new();
    lab.p.backend.crash_at("start_reaper", Point::After);
    assert_eq!(
        refusal_of(lab.establish()),
        (Step::StartReaper, Reason::Crashed)
    );
    let policy = lab.policy();
    lab.advance(policy.sweep_after + 3 * policy.poll_interval);
    assert!(lab.p.census_pass(INC).unwrap().swept);
    // A verb that finished after the sweep leaves bytes; a late `refuse` will be rejected as
    // swept, and the rejection cannot be written.
    lab.host().write_file("/work/outputs/late.txt", 64);
    let node = lab.node_handle();
    lab.p
        .backend
        .request(&node, &InboxRequest::Refuse)
        .expect("queued");
    lab.p.backend.faults.store_writes_before_failure = Some(0);
    let report = lab.p.backend.tick_now();
    assert_eq!(report.blocked, Some(Blocked::RowWriteFailed));
    assert!(
        lab.host().disk("/work/outputs/late.txt").exists(),
        "the tick ended before it converged the lane to zero"
    );
    assert_eq!(
        inbox_names(&lab),
        vec!["00000001-refuse.json".to_owned()],
        "the request stays"
    );
    // A healthy fire writes the rejection, consumes the request and converges.
    lab.p.backend.tick_now();
    assert!(!lab.host().disk("/work/outputs/late.txt").exists());
    assert!(inbox_names(&lab).is_empty());
}

#[test]
fn a_request_that_cannot_be_removed_ends_the_tick_and_is_applied_again_not_lost() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.lane_works();
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Renew {
                new_ours: lab.lease().ours - 60,
            },
        )
        .unwrap();
    lab.p.backend.faults.store_remove_fails = true;
    let report = lab.p.backend.tick_now();
    assert_eq!(report.blocked, Some(Blocked::RowWriteFailed));
    assert_eq!(inbox_names(&lab).len(), 1, "the request is still queued");
    lab.p.backend.faults.store_remove_fails = false;
    lab.p.backend.tick_now();
    assert!(inbox_names(&lab).is_empty());
    let applied = lab
        .actions()
        .iter()
        .filter(|a| matches!(a, Action::Applied(name) if name.ends_with("-renew.json")))
        .count();
    assert_eq!(
        applied, 2,
        "applied in the tick that could not remove it, and again"
    );
}

#[test]
fn an_unreadable_request_keeps_its_own_bytes_and_a_vanished_one_is_left_alone() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let mut store = lab.p.backend.store();
    let garbage = "{ this is not a request";
    assert_eq!(
        store.create_new("inbox/00000007-stop.json", garbage),
        Ok(true)
    );
    lab.p.backend.tick_now();
    assert_eq!(
        store
            .read("inbox/rejected/00000007-stop.json.unreadable")
            .as_deref(),
        Some(garbage),
        "the bytes themselves are kept, not an empty file"
    );
    assert!(inbox_names(&lab).is_empty());
}

#[test]
fn a_failed_tick_asks_to_fire_a_poll_after_it_ended_not_after_it_began() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.faults.quiesce_takes = 40;
    lab.p.backend.faults.capture_takes = 25;
    to_teardown(&mut lab);
    move_clocks(&mut lab, 1);
    let began = lab.p.backend.node_clock.now();
    // W1 lands (the window opens), the work takes 65 s, and the next write fails.
    lab.p.backend.faults.store_writes_before_failure = Some(2);
    let report = lab.p.backend.tick_now();
    assert_eq!(report.blocked, Some(Blocked::RowWriteFailed));
    let ended = lab.p.backend.node_clock.now();
    assert!(ended >= began + 65, "{began} -> {ended}");
    assert_eq!(report.next_fire, ended + policy.poll_interval);
}

#[test]
fn request_numbers_are_never_issued_twice_and_a_counter_that_cannot_be_written_makes_no_request() {
    use super::super::nodefiles::{push_request, INBOX_SEQ};
    use super::super::store::FlakyStore;
    let mut lab = Lab::new();
    let _ = lab.est();
    let mut store = lab.p.backend.store();
    store.write(INBOX_SEQ, "5").unwrap(); // a crash after the counter, before the request
    push_request(&mut store, &InboxRequest::Begin).unwrap();
    assert_eq!(inbox_names(&lab), vec!["00000006-begin.json".to_owned()]);
    assert_eq!(store.read(INBOX_SEQ).as_deref(), Some("6"));
    let mut flaky = FlakyStore {
        inner: lab.p.backend.store(),
        writes_left: Some(0),
        remove_fails: false,
        unreadable: Vec::new(),
    };
    assert!(push_request(&mut flaky, &InboxRequest::Stop).is_err());
    assert_eq!(
        inbox_names(&lab).len(),
        1,
        "no request without its number recorded"
    );
}

#[test]
fn a_lease_file_that_is_missing_or_corrupt_is_never_replaced_by_the_row_copy() {
    for (name, text) in [("corrupt", Some("{ not a lease")), ("missing", None)] {
        let mut lab = Lab::new();
        lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
        let _ = lab.est();
        lab.lane_works();
        let effective = lab.lease().effective;
        match text {
            Some(text) => lab
                .p
                .backend
                .lane_writes_contract_file(LEASE, text)
                .unwrap(),
            None => {
                let mut store = lab.p.backend.store();
                store.remove(LEASE).unwrap();
            }
        }
        let now = lab.p.backend.node_clock.now();
        lab.advance(effective - now - 1);
        lab.advance(6 * lab.policy().poll_interval);
        assert_eq!(
            lab.node().last_outcome.as_deref(),
            Some("lease_unreadable"),
            "{name}"
        );
        assert_eq!(
            lab.p.backend.store().read(LEASE).as_deref(),
            text,
            "{name}: the evidence is left as it was"
        );
        for acted in [Action::Warned, Action::Quiesced, Action::Deleted] {
            assert_eq!(lab.count(&acted), 0, "{name}: {acted:?}");
        }
        assert!(lab.lane_bytes() > 0, "{name}");
    }
}

#[test]
fn a_hung_call_is_abandoned_at_its_monotonic_limit_and_only_that_much_time_passes() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.export_takes = 1_000_000;
    to_teardown(&mut lab);
    let before = lab.p.backend.mono.now();
    let scope_kills = lab.host().scope_kills();
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "client-timeout"
    );
    assert_eq!(
        lab.host().scope_kills(),
        scope_kills + 1,
        "the child is killed"
    );
    let passed = lab.p.backend.mono.now() - before;
    assert!(
        passed <= policy.poll_interval + policy.quiesce + policy.export,
        "the call was abandoned at the window's end, not run to completion: {passed} s"
    );
    // The operation may have framed and landed objects; its id is spent and never reused.
    assert!(lab.p.backend.channel.framed(&operation_id(INC, 1)));
    lab.p.backend.channel.export_takes = 0;
    lab.advance(3 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_ne!(
        lab.node()
            .sections
            .export
            .attempts
            .last()
            .unwrap()
            .operation_id,
        operation_id(INC, 1)
    );
}

#[test]
fn the_limit_the_call_is_made_under_is_what_is_left_on_the_monotonic_clock() {
    // Time spent in each step (a long bundle build among them), and a wall clock that jumps in
    // the capture: forward, or back by less than the time the steps before it spent so that the
    // wall chain still holds. Neither may shorten or lengthen what the call is allowed.
    for step in [40, -30] {
        let mut lab = Lab::new();
        let policy = lab.policy();
        let _ = lab.est();
        lab.lane_works();
        dirty(&lab, 2);
        lab.p.backend.faults.quiesce_takes = 11;
        lab.p.backend.faults.bundle_takes = 70;
        lab.p.backend.faults.capture_takes = 13;
        lab.p.backend.faults.capture_wall_step = step;
        to_teardown(&mut lab);
        lab.advance(policy.poll_interval);
        let limits = lab.p.backend.channel.limits.clone();
        assert_eq!(
            limits,
            vec![policy.quiesce + policy.export - (11 + 70 + 13)],
            "the monotonic seconds the window had left when the call began (wall step {step})"
        );
    }
}

// ---------- geometry: the declaration is the plan, path by path ----------

fn at_second_root(lab: &mut Lab) {
    // The envspec's checkout is under /work2: the planned slot, the incarnation root and the
    // outputs allocation all move with it.
    for spec in lab.p.policy.envspecs.values_mut() {
        spec.checkout_root = "/work2/checkout".to_owned();
    }
    lab.p.backend.faults.checkout.as_mut().unwrap().root = "/work2/checkout".to_owned();
    lab.host().set_git(
        "/work2/checkout",
        &GitState {
            head: "head-1".to_owned(),
            upstream: "origin/main".to_owned(),
            ..GitState::default()
        },
    );
}

#[test]
fn a_lane_under_another_incarnation_root_exports_and_deletes_there() {
    use super::super::nodefiles::{Manifest, MANIFEST};
    let mut lab = Lab::new();
    at_second_root(&mut lab);
    let _ = lab.establish_with(with_evidence).expect("establishes");
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
    assert_eq!(declaration.incarnation_root, "/work2");
    assert_eq!(declaration.checkout(), "/work2/checkout");
    let manifest: Manifest = load(&lab.p.backend.store(), MANIFEST).unwrap();
    let listed: BTreeSet<&str> = manifest.entries.iter().map(|e| e.path.as_str()).collect();
    assert!(
        listed.contains("/work2/checkout") && listed.contains("/work2/outputs"),
        "{listed:?}"
    );
    lab.host().write_file("/work2/outputs/result.txt", 128);
    to_teardown(&mut lab);
    lab.advance(4 * lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert!(
        export.receipts.iter().any(|r| r.output_id == "evidence"),
        "the export read the outputs where the declaration says they are"
    );
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
    for gone in ["/work2/outputs", "/work2/checkout"] {
        assert!(
            !lab.host().disk(gone).exists(),
            "{gone} was deleted and verified"
        );
    }
}

#[test]
fn a_slot_the_request_states_that_is_not_where_the_checkout_is_is_refused_at_the_probe() {
    let mut lab = Lab::new();
    let outcome = lab.establish_with(|request| {
        request
            .path_overrides
            .push((Category::Slot, "/work2/checkout".to_owned()));
        request
            .path_overrides
            .push((Category::Outputs, "/work2/outputs".to_owned()));
    });
    assert_eq!(refusal_of(outcome), (Step::Probe, Reason::EgressPlanWrong));
    assert!(
        !lab.p
            .backend
            .log
            .iter()
            .any(|verb| verb == "write_contract"),
        "no contract was written with a root the checkout is not under"
    );
}

#[test]
fn a_second_cache_the_request_states_is_a_lane_root_the_manifest_lists_and_the_delete_reaches() {
    use super::super::nodefiles::{Manifest, MANIFEST};
    let mut lab = Lab::new();
    let _ = lab
        .establish_with(|request| {
            request
                .extra_paths
                .push((Category::Cache, "/lane/inc-1/cache2".to_owned(), GIB / 8))
        })
        .expect("establishes");
    lab.lane_works();
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
    let paths: Vec<&str> = declaration
        .allocations
        .iter()
        .filter_map(|a| a.path.as_deref())
        .collect();
    assert!(paths.contains(&"/lane/inc-1/cache2"), "{paths:?}");
    let manifest: Manifest = load(&lab.p.backend.store(), MANIFEST).unwrap();
    assert!(manifest
        .entries
        .iter()
        .any(|e| e.path == "/lane/inc-1/cache2"));
    assert!(
        lab.row()
            .allocations
            .iter()
            .any(|a| a.path.as_deref() == Some("/lane/inc-1/cache2")),
        "the census row counts it too"
    );
    assert!(lab
        .p
        .backend
        .lane_writes("/lane/inc-1/cache2/blob.bin", 4096)
        .is_ok());
    to_teardown(&mut lab);
    lab.advance(4 * lab.policy().poll_interval);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
    assert!(!lab.host().disk("/lane/inc-1/cache2").exists());
    assert_eq!(lab.lane_bytes(), 0);
}

#[test]
fn the_lane_handle_follows_no_link_planted_inside_a_lane_root() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let contract = lab.host().contract_dir();
    let link = lab.host().disk("/work/outputs/door");
    std::os::unix::fs::symlink(&contract, &link).expect("a link the lane planted");
    let before = std::fs::read_to_string(contract.join(DECLARATION)).unwrap();
    let refused = lab
        .p
        .backend
        .lane_writes("/work/outputs/door/declaration.json", 16)
        .unwrap_err();
    assert!(refused.contains("link"), "{refused}");
    assert_eq!(
        std::fs::read_to_string(contract.join(DECLARATION)).unwrap(),
        before,
        "the contract is as it was"
    );
    assert!(lab
        .p
        .backend
        .lane_writes("/work/outputs/fine.txt", 16)
        .is_ok());
}

// ---------- delta review 2: the call's deadline is debited, a killed call lands part ----------

/// The window leaves exactly `min_export_window` on the monotonic clock when the call is made.
fn leave_only_the_minimum_window(lab: &mut Lab) {
    let policy = lab.policy();
    lab.p.backend.faults.capture_takes = policy.quiesce + policy.export - policy.min_export_window;
    lab.p.backend.channel.clocks =
        vec![lab.p.backend.mono.clone(), lab.p.backend.node_clock.clone()];
}

#[test]
fn a_stall_before_the_call_is_debited_from_its_limit_and_a_call_killed_before_the_door_ran_lands_nothing(
) {
    let policy = PlacementPolicy::proposal();
    // The CLI stalls 300 s after the lane was captured with only the minimum window left: the
    // client's limit runs from before the stall, so it kills the call at 60 s, before the door
    // did anything. The monotonic clock ends at the deadline, not 240 s past it.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    leave_only_the_minimum_window(&mut lab);
    lab.p.backend.channel.stall_before_call = 300;
    to_teardown(&mut lab);
    let before = lab.p.backend.mono.now();
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "client-timeout"
    );
    assert!(
        lab.p.backend.channel.limits[0] <= policy.min_export_window,
        "the call was made under what the window had left: {:?}",
        lab.p.backend.channel.limits
    );
    assert!(
        lab.p.backend.mono.now() - before <= policy.poll_interval + policy.quiesce + policy.export,
        "the stall did not carry the clock past the deadline"
    );
    assert!(
        !lab.p.backend.channel.framed(&operation_id(INC, 1)),
        "the door never ran"
    );
    assert_eq!(lab.p.backend.channel.puts, 0);
    assert_ne!(export.state, ExportState::Exported);
    assert!(
        lab.lane_bytes() > 0,
        "nothing was deleted on a call that never landed"
    );

    // A stall of 301 s used to be read as a clock-bound refusal by the door; the client had
    // already killed the call.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    leave_only_the_minimum_window(&mut lab);
    lab.p.backend.channel.stall_before_call = 301;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    assert_eq!(attempt.reason.unwrap().kind, "client-timeout");
}

#[test]
fn a_call_killed_part_way_lands_part_of_an_operation_and_the_harvest_finds_that() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    leave_only_the_minimum_window(&mut lab);
    // Three declared outputs; the call needs twice the 60 s it has, so a third of the work, one
    // output, is done when the client kills it.
    lab.p.backend.channel.export_takes = 2 * policy.min_export_window;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    let op = operation_id(INC, 1);
    assert!(lab.p.backend.channel.framed(&op), "the door had begun");
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).unwrap();
    let auth = super::super::export::auth_from(
        &super::super::nodefiles::load::<super::super::nodefiles::Credential>(
            &lab.p.backend.store(),
            super::super::nodefiles::NODE_CREDENTIAL,
        )
        .unwrap(),
    );
    let held = lab.p.backend.channel.export_status(&auth, &op).unwrap();
    assert_eq!(held.status, ReceiptStatus::Partial, "part of the operation");
    assert_eq!(held.exported.len(), 1, "one output landed before the kill");
    assert_eq!(held.remaining.len(), 2);
    assert!(!held.teardown_allowed);
    assert_eq!(declaration.outputs.len(), 3);
    assert_ne!(
        export.state,
        ExportState::Exported,
        "nothing is deleted on it"
    );
    assert!(lab.lane_bytes() > 0);
    // The harvest copy of that listing is what a coordinator reads once the node is gone.
    lab.p.backend.platform_expires();
    let reading = lab
        .p
        .census_pass(INC)
        .expect("row")
        .export_reconciliation
        .expect("a reading");
    assert_eq!(reading.channel_holds, ChannelHolds::Some);
    assert_eq!(reading.objects.len(), 1);
    assert!(!reading.missing.is_empty());
}

#[test]
fn a_continuation_needs_monotonic_time_left_whatever_the_wall_chain_says() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    // The spent answer comes back after the monotonic clock has run nearly to the deadline while
    // the wall clock stood still, so the wall chain still looks whole: only the monotonic
    // clock knows the window is spent.
    lab.p.backend.channel.export_takes =
        policy.quiesce + policy.export - policy.min_export_window + 1;
    lab.p.backend.channel.clocks = vec![lab.p.backend.mono.clone()];
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts.len(), 1, "no continuation was sent");
    assert_eq!(lab.p.backend.channel.calls, 1);
    assert_eq!(
        export.window.as_ref().unwrap().closed_as,
        Some(ClosedAs::Spent),
        "W2w closed the window"
    );
}

#[test]
fn a_second_cache_is_its_own_allocation_at_census_with_its_own_face_and_reading() {
    let mut lab = Lab::new();
    let _ = lab
        .establish_with(|request| {
            request
                .extra_paths
                .push((Category::Cache, "/lane/inc-1/cache2".to_owned(), GIB / 8))
        })
        .expect("establishes");
    lab.lane_works();
    lab.p
        .backend
        .lane_writes("/lane/inc-1/cache/first.bin", 1000)
        .unwrap();
    lab.p
        .backend
        .lane_writes("/lane/inc-1/cache2/second.bin", 4096)
        .unwrap();
    lab.advance(lab.policy().poll_interval);
    let row = lab.p.census_pass(INC).expect("row");
    let caches: Vec<_> = row
        .allocations
        .iter()
        .filter(|a| a.category == Category::Cache)
        .collect();
    assert_eq!(
        caches.len(),
        2,
        "two caches, not one overwritten by the other"
    );
    let first = caches
        .iter()
        .find(|a| a.path.as_deref() == Some("/lane/inc-1/cache"))
        .expect("the default cache");
    let second = caches
        .iter()
        .find(|a| a.path.as_deref() == Some("/lane/inc-1/cache2"))
        .expect("the second cache");
    assert_eq!(second.face_bytes, GIB / 8, "it was asked for, and charged");
    assert_ne!(first.face_bytes, second.face_bytes);
    assert_eq!(
        first.last_known_referenced,
        Some(lab.host().measure("/lane/inc-1/cache").unwrap())
    );
    assert_eq!(
        second.last_known_referenced,
        Some(lab.host().measure("/lane/inc-1/cache2").unwrap())
    );
    assert!(second.last_known_referenced > first.last_known_referenced);
}

// ---------- delta review 2: the hash chain is anchored and compared ----------

fn forge_the_lease(lab: &Lab) {
    // A lease for this incarnation that parses, with a later `effective`: not foreign, not
    // corrupt, only not what the reaper wrote.
    let mut forged = lab.lease();
    forged.effective += 3600;
    lab.p
        .backend
        .lane_writes_contract_file(LEASE, &serde_json::to_string_pretty(&forged).unwrap())
        .expect("an accident-only boundary does not prevent the write");
}

#[test]
fn a_lease_the_lane_rewrote_is_tamper_before_the_next_fire_and_the_chain_is_never_repaired() {
    // Before any fire sees it: the coordinator reads the files as they are now against the
    // digest the reaper wrote.
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    forge_the_lease(&lab);
    assert!(
        lab.p.census_pass(INC).unwrap().tamper,
        "a valid lease that the reaper did not write is a break at the next observation"
    );

    // After a fire has seen it and acted on what the files say: the chain is broken for good, its
    // head is not recomputed over the forged lease, and later fires do not repair it.
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    let head = lab.node().chain_head;
    forge_the_lease(&lab);
    // A fire that sees the forged lease (the scheduler may skip idle fires, so the test fires
    // the reaper itself, twice).
    for _ in 0..2 {
        lab.p.backend.tick_now();
        lab.advance(lab.policy().poll_interval);
    }
    assert_eq!(
        lab.node().chain_head,
        head,
        "the head is not silently rehashed over the lease the lane wrote"
    );
    assert!(lab.node().chain_broken, "the reaper recorded the break");
    assert!(lab.p.census_pass(INC).unwrap().tamper);
    lab.p.backend.tick_now();
    assert_eq!(lab.node().chain_head, head, "and no later fire repairs it");
    assert!(
        lab.p.census_pass(INC).unwrap().tamper,
        "the flag is not cleared either"
    );
}

#[test]
fn a_lease_that_does_not_parse_is_tamper_and_the_node_still_answers() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    lab.p
        .backend
        .lane_writes_contract_file(LEASE, "{ not a lease")
        .expect("an accident-only boundary does not prevent the write");
    let row = lab.p.census_pass(INC).unwrap();
    assert_eq!(
        row.node,
        Reachable::Yes,
        "a corrupt lease is not a silent node"
    );
    assert!(row.tamper, "it is tamper");
}

#[test]
fn leases_the_reaper_extended_move_the_chain_and_the_anchor_and_are_no_tamper() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let est = lab.est();
    lab.advance(lab.policy().poll_interval);
    let first = lab.p.census_pass(INC).unwrap();
    assert!(!first.tamper);
    let anchor = first.contract_chain_anchor.clone();
    // Two renewals, two fires, and no observation between them: the anchor is two links back,
    // which the node's chain still reaches.
    for _ in 0..2 {
        let ours = lab.lease().ours;
        lab.p
            .backend
            .request(
                &est.node,
                &InboxRequest::Renew {
                    new_ours: ours - 60,
                },
            )
            .unwrap();
        lab.advance(lab.policy().poll_interval);
    }
    assert!(lab.node().chain_head != *first.contract_hash_chain.last().unwrap());
    let row = lab.p.census_pass(INC).unwrap();
    assert!(!row.tamper, "the reaper's own changes are no tamper");
    assert_eq!(
        row.contract_hash_chain.len(),
        first.contract_hash_chain.len() + 2
    );
    assert_ne!(row.contract_chain_anchor, anchor, "the anchor moved");
    assert_eq!(
        row.contract_chain_anchor,
        *row.contract_hash_chain.last().unwrap()
    );
    assert!(row.contract_hash_chain.contains(&anchor));
}

#[test]
fn a_chain_that_does_not_reach_the_anchor_is_tamper() {
    use super::super::nodefiles::{NodeRow, ROW};
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    // The lane rewrites the reaper's row, history included: a chain of its own making.
    let mut node: NodeRow = load(&lab.p.backend.store(), ROW).unwrap();
    node.chain_links = vec!["a-chain-of-the-lanes-own".to_owned()];
    node.chain_head = "a-chain-of-the-lanes-own".to_owned();
    lab.p
        .backend
        .lane_writes_contract_file(ROW, &serde_json::to_string_pretty(&node).unwrap())
        .unwrap();
    assert!(lab.p.census_pass(INC).unwrap().tamper);
}

// ---------- delta review 2: a missing file is not an unreadable one ----------

fn put_inbox_bytes(lab: &Lab, name: &str, bytes: &[u8]) {
    let dir = lab.p.backend.host().contract_dir().join("inbox");
    std::fs::create_dir_all(&dir).expect("the inbox directory");
    std::fs::write(dir.join(name), bytes).expect("a request file the test planted");
}

#[test]
fn a_request_whose_bytes_are_not_text_keeps_its_bytes_and_a_later_one_applies_after_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let bytes: Vec<u8> = vec![b'{', 0xff, 0xfe, b'"', 0x80, 0x00];
    put_inbox_bytes(&lab, "00000005-stop.json", &bytes);
    let mut store = lab.p.backend.store();
    let stop = serde_json::to_string(&InboxRequest::Stop).unwrap();
    assert_eq!(
        store.create_new("inbox/00000006-stop.json", &stop),
        Ok(true)
    );
    let report = lab.p.backend.tick_now();
    let kept = lab
        .p
        .backend
        .host()
        .contract_dir()
        .join("inbox/rejected/00000005-stop.json.unreadable");
    assert_eq!(
        std::fs::read(kept).expect("its bytes are kept"),
        bytes,
        "byte for byte, not a lossy copy"
    );
    assert!(
        inbox_names(&lab).is_empty(),
        "it is consumed, not left to be skipped each fire"
    );
    let at = |wanted: &Action| report.actions.iter().position(|action| action == wanted);
    let rejected = at(&Action::Rejected(
        "00000005-stop.json".to_owned(),
        "unreadable".to_owned(),
    ))
    .expect("the rejection is reported");
    let applied =
        at(&Action::Applied("00000006-stop.json".to_owned())).expect("the later request applies");
    assert!(rejected < applied, "in the order of their numbers");
}

#[test]
fn a_request_that_cannot_be_read_ends_the_tick_and_no_later_request_applies_around_it() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let mut store = lab.p.backend.store();
    let begin = serde_json::to_string(&InboxRequest::Begin).unwrap();
    let stop = serde_json::to_string(&InboxRequest::Stop).unwrap();
    assert_eq!(
        store.create_new("inbox/00000005-begin.json", &begin),
        Ok(true)
    );
    assert_eq!(
        store.create_new("inbox/00000006-stop.json", &stop),
        Ok(true)
    );
    lab.p.backend.faults.store_unreadable = vec!["inbox/00000005-begin.json".to_owned()];
    let report = lab.p.backend.tick_now();
    assert_eq!(
        report.blocked,
        Some(Blocked::InboxUnreadable(
            "inbox/00000005-begin.json".to_owned()
        )),
        "the tick says what stopped it"
    );
    assert!(
        !report
            .actions
            .iter()
            .any(|action| matches!(action, Action::Applied(_) | Action::Rejected(..))),
        "nothing was applied or rejected around it: {:?}",
        report.actions
    );
    assert_eq!(inbox_names(&lab).len(), 2, "both stay for the next fire");
    assert!(
        lab.node().teardown_start.is_none(),
        "the later stop did not apply"
    );
    assert!(lab.p.backend.store().list("inbox/rejected").is_empty());

    // The disk answers again: both apply, in order.
    lab.p.backend.faults.store_unreadable.clear();
    let report = lab.p.backend.tick_now();
    let applied: Vec<_> = report
        .actions
        .iter()
        .filter_map(|action| match action {
            Action::Applied(name) => Some(name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(applied, vec!["00000005-begin.json", "00000006-stop.json"]);
    assert!(inbox_names(&lab).is_empty());
}

#[test]
fn a_request_counter_that_is_not_a_number_refuses_the_request_instead_of_starting_again() {
    use super::super::nodefiles::{push_request, INBOX_SEQ};
    let lab = Lab::new();
    let mut store = lab.p.backend.store();
    store.write(INBOX_SEQ, "not a number").unwrap();
    assert!(
        push_request(&mut store, &InboxRequest::Stop).is_err(),
        "a corrupt counter is not zero"
    );
    assert!(store.list("inbox").is_empty(), "no request was made");
    std::fs::write(
        lab.p.backend.host().contract_dir().join(INBOX_SEQ),
        [0xff, 0xfe],
    )
    .unwrap();
    assert!(
        push_request(&mut store, &InboxRequest::Stop).is_err(),
        "nor is one that is not text"
    );
    assert!(store.list("inbox").is_empty());
    store.write(INBOX_SEQ, " 7\n").unwrap();
    push_request(&mut store, &InboxRequest::Stop).unwrap();
    assert_eq!(store.list("inbox"), vec!["00000008-stop.json".to_owned()]);
}

#[test]
fn a_lease_whose_bytes_are_not_text_is_tamper_and_the_node_still_answers() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    let path = lab.p.backend.host().contract_dir().join(LEASE);
    std::fs::write(path, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    let row = lab.p.census_pass(INC).unwrap();
    assert_eq!(
        row.node,
        Reachable::Yes,
        "a lease nobody can read is not a silent node"
    );
    assert!(row.tamper);
}

// ---------- delta review 2: a bundle build that fails leaves nothing the door can hash ----------

fn the_bundle_path(lab: &Lab) -> String {
    let declaration: Declaration = load(&lab.p.backend.store(), DECLARATION).expect("declaration");
    declaration.output_abs(&declaration.bundle().output_id)
}

#[test]
fn a_bundle_build_that_dies_part_way_is_cleared_before_the_door_can_hash_what_it_left() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 1);
    lab.host().make_bundle_fail_part_way(false);
    to_teardown(&mut lab);
    lab.advance(2 * policy.poll_interval);
    let bundle = the_bundle_path(&lab);
    assert!(
        !lab.host().disk(&bundle).exists(),
        "the half-written file is gone, not left for the door to hash"
    );
    let export = lab.node().sections.export;
    assert_ne!(export.state, ExportState::Exported);
    assert_ne!(
        export.rescue,
        Some(RescueState::Present),
        "a rescue that was never finished is no rescue"
    );
    assert!(export.remaining.iter().any(|r| r.name == "rescue-missing"));
    assert!(
        lab.lane_bytes() > 0,
        "nothing is deleted on the strength of it"
    );

    // The build works again: the next window exports a whole bundle.
    lab.host().heal_bundle();
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_eq!(
        lab.node().sections.export.rescue,
        Some(RescueState::Present)
    );
}

#[test]
fn a_half_built_bundle_that_cannot_be_cleared_makes_the_window_not_call() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 1);
    lab.host().make_bundle_fail_part_way(true);
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let attempt = lab.node().sections.export.attempts[0].clone();
    assert_eq!(attempt.answer, AttemptAnswer::NotCalled);
    assert_eq!(attempt.reason.unwrap().kind, "rescue-clear-failed");
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "no call carries a file nobody could clear"
    );
    assert!(lab.lane_bytes() > 0);
    lab.host().heal_bundle();
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
}

// ---------- delta review 2: unattributed rows, owner kinds, and whose numbers govern ----------

#[test]
fn a_lane_cannot_establish_itself_as_unattributed_or_as_a_kind_nobody_named() {
    for kind in ["unattributed", "", "orphan"] {
        let mut lab = Lab::new();
        let refusal = lab
            .establish_with(|request| request.owner.kind = kind.to_owned())
            .expect_err("an owner kind the census would not accept is refused");
        assert_eq!(
            (refusal.step, refusal.reason),
            (Step::Preflight, Reason::DeclarationInvalid),
            "{kind:?}"
        );
        assert!(
            lab.p.rows.load(INC).is_none(),
            "refused before anything was created: {kind:?}"
        );
    }
    for kind in ["lane", "run", "gate", "cache", "outputs", "salvage"] {
        let mut lab = Lab::new();
        assert!(
            lab.establish_with(|request| request.owner.kind = kind.to_owned())
                .is_ok(),
            "{kind}"
        );
    }
}

#[test]
fn an_unattributed_tree_is_keyed_by_machine_and_path_and_not_by_pool() {
    let policy = PlacementPolicy::proposal();
    let row = |machine: &str, pool: &str| {
        Row::unattributed(machine, pool, "/lane/orphan", 4096, &policy, START)
    };
    assert_ne!(
        row("machine-a", "pool-0").incarnation,
        row("machine-b", "pool-0").incarnation,
        "the same path on two machines is two trees"
    );
    assert_eq!(
        row("machine-a", "pool-0").incarnation,
        row("machine-a", "pool-9").incarnation,
        "the pool it was measured in is not part of its identity"
    );
}

#[test]
fn the_doubt_budget_is_the_one_pinned_at_establish_whatever_the_caller_names() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let pinned = lab.policy();
    lab.p.backend.faults.platform_unreadable = true;
    lab.advance(pinned.lane_lease);
    let at = lab.p.now();
    let row = lab.p.census_pass(INC).unwrap();
    assert!(row.pinned_policy.is_some());
    let mut short = pinned.clone();
    short.doubt_budget = 1;
    let mut huge = pinned.clone();
    huge.doubt_budget = Secs::MAX;
    assert!(
        row.ask(at + 1, &short).is_none(),
        "a caller's one-second budget is not what the contract pinned"
    );
    assert!(row.ask(at + pinned.doubt_budget, &short).is_some());
    assert!(
        row.ask(at + pinned.doubt_budget, &huge).is_some(),
        "nor does a huge figure from the caller stretch it, or overflow what follows"
    );
}

#[test]
fn the_census_sum_is_refused_while_a_row_file_cannot_be_read_and_never_taken_over_the_rest() {
    let mut lab = Lab::new();
    let _ = lab.est();
    let now = lab.p.now();
    let policy = lab.policy();
    let whole = lab
        .p
        .rows
        .census()
        .disk_occupancy(now, &policy)
        .expect("every row parses");
    assert!(whole > 0);
    std::fs::write(lab._dir.0.join("coord/rows/inc-x.json"), "{ not a row").unwrap();
    let census = lab.p.rows.census();
    assert_eq!(census.rows.len(), 1, "the row that parses is still there");
    assert_eq!(
        census.disk_occupancy(now, &policy),
        Err(vec!["inc-x".to_owned()]),
        "a sum over the rows that happen to read would look complete and not be"
    );
}

#[test]
fn a_rescue_already_present_is_left_alone_by_a_later_partial_or_refused_answer() {
    // The cases of the answer table that say "unchanged" start from a rescue that was already
    // judged, not only from none: clearing it would pass the cases that start empty.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    dirty(&lab, 1);
    lab.p.backend.channel.stop_after = Some(2);
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Partial);
    assert_eq!(
        export.rescue,
        Some(RescueState::Present),
        "the bundle landed in a partial answer"
    );
    // A later answer with a failed check on another output: partial, and the rescue is not
    // cleared by it.
    lab.p.backend.channel.stop_after = None;
    lab.p.backend.channel.lie_hash = true;
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Partial);
    assert_eq!(
        export.rescue,
        Some(RescueState::Present),
        "a partial answer with a failed check leaves the judged rescue alone"
    );
    // A later refusal for another reason: refused, and the rescue is still not cleared.
    lab.p.backend.channel.lie_hash = false;
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Refused);
    assert_eq!(
        export.rescue,
        Some(RescueState::Present),
        "refused for another reason: unchanged"
    );
}

#[test]
fn a_window_of_several_calls_updates_the_ask_counters_once_through_real_ticks() {
    // `close_window` called directly shows one close per call of the helper; this is the real
    // thing: a window whose door answers spent twice, the second time with no monotonic time
    // left for a continuation, so it closes with two attempts and two calls.
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 5;
    lab.p.backend.channel.export_takes =
        (policy.quiesce + policy.export - policy.min_export_window) / 2 + 1;
    lab.p.backend.channel.clocks = vec![lab.p.backend.mono.clone()];
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts.len(), 2, "two calls in the one window");
    assert_eq!(lab.p.backend.channel.calls, 2);
    assert_eq!(export.window.as_ref().unwrap().calls, 2);
    assert_eq!(
        export.window.as_ref().unwrap().closed_as,
        Some(ClosedAs::Spent)
    );
    assert_eq!(
        export.asks.spent.windows, 1,
        "one window, however many calls it held"
    );
    assert_eq!(export.asks.refusal.count, 0);
    // The next window is a second one, and the counter says two.
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.asks.spent.windows, 2);
    assert_eq!(export.attempts.len(), 4);
}

// ---------- delta review 3: the chain across a failed tick, admission, and settlement ----------

/// A renewal sent to the node and one fire with `writes` durable writes allowed (and, with
/// `remove_fails`, a disk that will not forget the request), then two clean fires.
fn renew_through_a_tick_that_dies(writes: Option<usize>, remove_fails: bool) -> Lab {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.lane_works();
    lab.advance(lab.policy().poll_interval);
    let ours = lab.lease().ours;
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Renew {
                new_ours: ours - 60,
            },
        )
        .unwrap();
    lab.p.backend.faults.store_writes_before_failure = writes;
    lab.p.backend.faults.store_remove_fails = remove_fails;
    lab.p.backend.tick_now();
    lab.p.backend.faults.store_remove_fails = false;
    lab.p.backend.faults.store_writes_before_failure = None;
    for _ in 0..2 {
        lab.p.backend.tick_now();
        lab.advance(lab.policy().poll_interval);
    }
    lab
}

#[test]
fn a_renewal_whose_tick_died_part_way_is_never_read_as_tamper_by_the_next_fire() {
    // The renewal's tick ends at every write it could end at, and once at the removal of the
    // request, after the lease was saved. Whatever the disk holds then is the reaper's own work.
    for (writes, remove_fails) in (0..12)
        .map(|writes| (Some(writes), false))
        .chain([(None, true)])
    {
        let mut lab = renew_through_a_tick_that_dies(writes, remove_fails);
        let node = lab.node();
        assert!(
            !node.chain_broken,
            "{writes:?}/{remove_fails}: the reaper's own acknowledged renewal broke the chain"
        );
        assert!(
            !lab.p.census_pass(INC).unwrap().tamper,
            "{writes:?}/{remove_fails}: and the coordinator reads no tamper"
        );
        let inbox: Vec<String> = lab.p.backend.store().list("inbox");
        assert!(
            inbox.is_empty(),
            "{writes:?}/{remove_fails}: the request was applied and removed"
        );
    }
}

#[test]
fn a_lease_that_is_missing_is_tamper_and_the_node_still_answers() {
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    std::fs::remove_file(lab.p.backend.host().contract_dir().join(LEASE)).unwrap();
    let row = lab.p.census_pass(INC).unwrap();
    assert_eq!(
        row.node,
        Reachable::Yes,
        "a node whose lease was taken away is not a silent node"
    );
    assert!(row.tamper);
}

#[test]
fn a_lane_that_rewrote_the_lease_and_the_digest_beside_it_but_left_the_links_is_tamper() {
    use super::super::nodefiles::{NodeRow, ROW};
    use super::super::reaper::files_digest;
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    // The easy forgery rewrites the history too (the test before this one). This one rewrites the
    // lease and the digest the reaper keeps of the files, so the files look as the reaper wrote
    // them, and leaves the links alone.
    let mut forged = lab.lease();
    forged.effective += 3600;
    let backend = &lab.p.backend;
    backend
        .lane_writes_contract_file(LEASE, &serde_json::to_string_pretty(&forged).unwrap())
        .unwrap();
    let mut node: NodeRow = load(&backend.store(), ROW).unwrap();
    node.files_digest = files_digest(&backend.store(), &forged);
    backend
        .lane_writes_contract_file(ROW, &serde_json::to_string_pretty(&node).unwrap())
        .unwrap();
    assert!(
        lab.p.census_pass(INC).unwrap().tamper,
        "the head is checked against the files it claims to be the digest of"
    );
}

#[test]
fn a_stated_extra_path_is_charged_at_node_admission() {
    let base = request();
    let planned = base.state_bytes + base.cache_bytes + base.outputs_bytes;
    let extra = GIB;
    for (what, set) in [
        (
            "free",
            Box::new(|lab: &mut Lab| lab.p.backend.faults.free_bytes = planned + extra / 2)
                as Box<dyn Fn(&mut Lab)>,
        ),
        (
            "pool-backed",
            Box::new(|lab: &mut Lab| {
                lab.p.backend.faults.pool_backed_bytes = Some(planned + extra / 2)
            }),
        ),
    ] {
        // The planned layout fits.
        let mut lab = Lab::new();
        set(&mut lab);
        assert!(lab.establish().is_ok(), "{what}: the planned layout fits");
        // The same request with a second cache that does not fit is refused at CreateSlot,
        // before the node is asked for bytes.
        let mut lab = Lab::new();
        set(&mut lab);
        let refusal = lab
            .establish_with(|request| {
                request
                    .extra_paths
                    .push((Category::Cache, "/lane/inc-1/cache2".to_owned(), extra))
            })
            .expect_err("the extra cache does not fit");
        assert_eq!(
            (refusal.step, refusal.reason),
            (Step::CreateSlot, Reason::ReservationBudgetExceeded),
            "{what}"
        );
        assert!(!lab.log_has("create_slot"), "{what}: nothing was created");
    }
}

#[test]
fn a_stall_that_eats_part_of_the_limit_leaves_the_door_the_rest_and_the_killed_call_lands_that_share(
) {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    leave_only_the_minimum_window(&mut lab);
    // The CLI stalls half the 60 s the client allows, and the door's work takes all 60: the
    // client kills the call when the door has done half of it, one of the three outputs. Without
    // the debit the door would have had the whole limit and landed all three.
    lab.p.backend.channel.stall_before_call = policy.min_export_window / 2;
    lab.p.backend.channel.export_takes = policy.min_export_window;
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    let op = operation_id(INC, 1);
    let auth = super::super::export::auth_from(
        &super::super::nodefiles::load::<super::super::nodefiles::Credential>(
            &lab.p.backend.store(),
            super::super::nodefiles::NODE_CREDENTIAL,
        )
        .unwrap(),
    );
    let held = lab.p.backend.channel.export_status(&auth, &op).unwrap();
    assert_eq!(held.status, ReceiptStatus::Partial);
    assert_eq!(
        held.exported.len(),
        1,
        "half the door's time, one output of three"
    );
    assert!(!held.teardown_allowed);
    assert_ne!(export.state, ExportState::Exported);
}

#[test]
fn a_second_lease_changing_request_during_the_same_outage_never_reads_as_tamper() {
    // The lease write keeps failing: the first renewal's tick dies at `writes` durable writes
    // (for some budgets after the row was written and before the lease was), a second, different
    // renewal is queued during the outage and its tick dies the same way, and only then does the
    // disk come back. Whatever the disk was left at, the reaper's own acknowledged work is no
    // tamper, at the census in the middle and at the clean fires after.
    for writes in 0..10 {
        let mut lab = Lab::new();
        let est = lab.est();
        lab.lane_works();
        lab.advance(lab.policy().poll_interval);
        let ours = lab.lease().ours;
        for new_ours in [ours - 60, ours - 120] {
            lab.p
                .backend
                .request(&est.node, &InboxRequest::Renew { new_ours })
                .unwrap();
            lab.p.backend.faults.store_writes_before_failure = Some(writes);
            lab.p.backend.tick_now();
        }
        assert!(
            !lab.p.census_pass(INC).unwrap().tamper,
            "{writes} writes: the census in the middle of the outage"
        );
        for _ in 0..2 {
            lab.p.backend.tick_now();
            lab.advance(lab.policy().poll_interval);
        }
        assert!(
            !lab.node().chain_broken,
            "{writes} writes: the reaper's own work broke the chain"
        );
        let row = lab.p.census_pass(INC).unwrap();
        assert!(
            !row.tamper,
            "{writes} writes: and the coordinator reads none"
        );
        assert_eq!(
            lab.lease().ours,
            ours - 120,
            "{writes} writes: both requests applied, in order"
        );
        assert!(lab.p.backend.store().list("inbox").is_empty());
    }
}

#[test]
fn a_revise_that_clamps_to_now_never_reads_as_tamper_through_a_failing_lease_write() {
    // A revision whose effective clamps to the node's clock is a different lease at every fire,
    // so the same request in the inbox is a new lease each time the first one fails to land.
    for writes in 0..10 {
        let mut lab = Lab::new();
        let est = lab.est();
        lab.lane_works();
        lab.advance(lab.policy().poll_interval);
        let policy = lab.policy();
        let lease = lab.lease();
        let now = lab.p.backend.node_clock.now();
        let skew = policy.skew() + (lease.effective - now) + 10;
        lab.p
            .backend
            .request(&est.node, &InboxRequest::Revise { skew })
            .unwrap();
        for _ in 0..2 {
            lab.p.backend.faults.store_writes_before_failure = Some(writes);
            lab.p.backend.tick_now();
            move_clocks(&mut lab, 7);
        }
        assert!(
            !lab.p.census_pass(INC).unwrap().tamper,
            "{writes} writes: the census in the middle of the outage"
        );
        lab.p.backend.tick_now();
        assert!(
            !lab.node().chain_broken,
            "{writes} writes: the reaper's own revision broke the chain"
        );
        assert!(!lab.p.census_pass(INC).unwrap().tamper, "{writes} writes");
    }
}

#[test]
fn a_chain_built_correctly_over_a_forged_lease_reaches_no_anchor_and_is_tamper() {
    use super::super::nodefiles::{digest, NodeRow, ROW};
    use super::super::reaper::files_digest;
    let mut lab = Lab::new();
    lab.p.backend.caps.contract_boundary = Boundary::AccidentOnly;
    let _ = lab.est();
    lab.advance(lab.policy().poll_interval);
    assert!(!lab.p.census_pass(INC).unwrap().tamper);
    // A forged lease, and a fresh chain over it that is right by every other check: one link, the
    // digest of the forged files over the empty string, and the row's digest to match. Only the
    // coordinator's anchor, a link it saw at establish, is missing from it.
    let mut forged = lab.lease();
    forged.effective += 3600;
    lab.p
        .backend
        .lane_writes_contract_file(LEASE, &serde_json::to_string_pretty(&forged).unwrap())
        .unwrap();
    let mut node: NodeRow = load(&lab.p.backend.store(), ROW).unwrap();
    let files = files_digest(&lab.p.backend.store(), &forged);
    let head = digest(&[Some(String::new()), Some(files.clone())]);
    node.files_digest = files;
    node.chain_links = vec![head.clone()];
    node.chain_head = head;
    node.pending_link = None;
    lab.p
        .backend
        .lane_writes_contract_file(ROW, &serde_json::to_string_pretty(&node).unwrap())
        .unwrap();
    assert!(
        lab.p.census_pass(INC).unwrap().tamper,
        "a chain that is whole in itself but does not contain what the coordinator anchored"
    );
}
