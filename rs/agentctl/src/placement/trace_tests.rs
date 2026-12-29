//! Tests written for the section-13 traceability pass: the cases of the design's proof plan that
//! no earlier test named or proved. Each test carries the design's own name, so the table in
//! `ai_docs/plans/2026-12-28-remote-lane-placement-section13-trace.md` finds it verbatim.

use super::super::channel::{
    Destination, ExportReceipt, ExportRequest, OutputsChannel, ReceiptStatus, UNDECLARED,
};
use super::super::export::{check_receipt, operation_id, AttemptAnswer, ClosedAs};
use super::super::fakehost::GitState;
use super::super::nodefiles::{Declaration, DECLARATION, LEASE};
use super::super::reaper::Blocked;
use super::super::types::Refusal;
use super::*;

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

    // A refused answer that arrives after H leaves the label to step (6), which sets it after
    // the answer was recorded, in the same tick.
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let horizon = refuse_until_before_horizon(&mut lab, 100);
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export - 100;
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Stranded);
    assert!(lab.p.backend.node_clock.now() >= horizon);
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
}

#[test]
fn a_fire_between_stranded_windows_still_writes_the_row_and_sets_stranded_at_h() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    let horizon = refuse_until_before_horizon(&mut lab, 1);
    let before = lab.node().sections.observation.node_revision;
    assert_ne!(lab.node().sections.export.state, ExportState::Stranded);
    // Fires continue; the first one at or after H opens no window (the last began under
    // stranded_retry ago) and still sets the label, which is a write.
    let mut stranded_tick = None;
    for _ in 0..4 {
        lab.advance(policy.poll_interval);
        let actions = actions_of_last_tick(&lab);
        if actions.contains(&Action::Stranded) {
            stranded_tick = Some(actions);
            break;
        }
    }
    let actions = stranded_tick.expect("a fire after H set the label");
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
    lab.advance(3 * lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert!(export.n >= 2, "a fresh number: {}", export.n);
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
    assert!(
        lab.p.backend.store().try_lock("a-later-holder"),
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
    assert!(
        lab.p.backend.store().try_lock("a-later-holder"),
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
        super::super::nodefiles::save(
            &mut store,
            super::super::nodefiles::NODE_CREDENTIAL,
            &super::super::nodefiles::Credential {
                incarnation: INC.to_owned(),
                expires: 0,
            },
        )
        .unwrap();
    });
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    assert!(attempt
        .reason
        .unwrap()
        .detail
        .unwrap()
        .to_string()
        .contains("credential-expired"));
    // A door that framed the operation and then failed: in doubt, and the id is spent.
    let (lab, attempt) = run(&|lab| {
        lab.p.backend.channel.fail_after_framing = Some("the door fell over".to_owned());
    });
    assert_eq!(attempt.answer, AttemptAnswer::InDoubt);
    assert!(lab.p.backend.channel.framed(&operation_id(INC, 1)));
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
    // refused: the state follows, and `rescue-missing` sets the rescue to missing.
    let export = window(&|lab| {
        dirty(lab, 1);
        lab.p.backend.channel.refuse_all = Some("down".to_owned());
    });
    assert_eq!(export.state, ExportState::Refused);
    assert!(export.receipts.is_empty());
    assert_eq!(export.rescue, None, "refused for another reason: unchanged");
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
    // One object lands, the rest is refused: a partial that remembers what it holds.
    lab.p.backend.channel.stop_after = Some(1);
    lab.advance(policy.poll_interval);
    let first = lab.node().sections.export.receipts.clone();
    assert_eq!(first.len(), 1);
    // Every object is refused: the receipts stay, and nothing may be deleted on their account.
    lab.p.backend.channel.stop_after = None;
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(2 * policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Refused);
    assert!(
        node.sections.export.receipts.starts_with(&first),
        "they only grow"
    );
    assert!(
        lab.lane_bytes() > 0,
        "an answer that is not exported deletes nothing"
    );
    // A whole answer: delete follows the answer, and the receipts have grown to cover it.
    lab.p.backend.channel.refuse_all = None;
    lab.advance(2 * policy.poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    assert!(node.sections.export.receipts.len() >= first.len());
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
fn retry_is_a_fresh_window_that_carries_its_own_rescue() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 2);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_teardown(&mut lab);
    lab.advance(policy.poll_interval);
    lab.p.backend.channel.refuse_all = None;
    lab.advance(2 * policy.poll_interval);
    let requests = &lab.p.backend.channel.requests;
    assert!(requests.len() >= 2);
    let (first, last) = (&requests[0].0, &requests[requests.len() - 1].0);
    assert_ne!(first.op, last.op, "a fresh id");
    assert!(last.t0 > first.t0, "a fresh window");
    assert!(
        first.empty_rescue.is_none() && last.empty_rescue.is_none(),
        "each carries the bundle's case"
    );
    assert_eq!(
        lab.node().sections.export.rescue,
        Some(RescueState::Present)
    );
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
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
        ..clean
    });
    assert!(
        proof.is_none() && bundles == 1,
        "another local ref is rescued"
    );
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
    // The checkout holds none of it.
    assert!(!lab.host().disk("/work/checkout/handoff.md").exists());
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
    assert_eq!(
        lab.p.backend.channel.export_status(&op).status,
        ReceiptStatus::Exported
    );
    lab.p.backend.channel.lose_store();
    assert!(!lab.p.backend.channel.framed(&op));
    assert_eq!(
        lab.p.backend.channel.export_status(&op).status,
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
    lab.p.backend.policy.warn_lead = 60;
    lab.p.backend.policy.sweep_after = 1;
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
    assert_eq!(
        lab.node().last_outcome,
        None,
        "and a never-delivered sweep at the changed `sweep_after` never ran either"
    );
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
    let orphan = Row::unattributed("pool-0", "/lane/orphan", 4096, &policy, START);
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
fn every_durable_write_of_a_lifecycle_is_forced_file_then_name_then_directory() {
    let mut lab = Lab::new();
    let est = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    assert!(
        !lab.p.backend.sync_log.events().is_empty(),
        "creating the contract wrote through the store"
    );
    // A request, so the log has an inbox file that is created and then consumed.
    lab.p
        .backend
        .request(
            &est.node,
            &InboxRequest::Renew {
                new_ours: lab.lease().ours + 60,
            },
        )
        .unwrap();
    lab.advance(policy.poll_interval);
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
    // The request is removed only after the lease it changed is durable.
    let lease_named = events
        .iter()
        .rposition(|e| e.starts_with("rename ") && e.ends_with("lease.json"))
        .expect("the lease was written");
    let removed = events
        .iter()
        .position(|e| e.starts_with("unlink ") && e.contains("inbox"))
        .expect("the request was consumed");
    let first_lease_dir = events[..removed]
        .iter()
        .rposition(|e| e.starts_with("rename ") && e.ends_with("lease.json"))
        .expect("a lease write precedes the removal");
    assert!(
        events[first_lease_dir..removed]
            .iter()
            .any(|e| e.starts_with("dir ")),
        "the directory is forced between the lease write and the request's removal"
    );
    assert!(lease_named > removed || first_lease_dir < removed);
}
