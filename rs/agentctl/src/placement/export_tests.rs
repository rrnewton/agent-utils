//! The export's proof (design section 8): windows and attempts, the durable writes, spent ids and
//! their continuations, the clock chain, the receipt check, the ask counters, the stranded label,
//! the stand-in handoff and the staged bundle. Each test is named for what it proves.

use super::super::channel::{ChannelConfig, ColdHome, OutputKind};
use super::super::export::{op_prefix, operation_id, AttemptAnswer, ClosedAs};
use super::super::fakehost::GitState;
use super::super::reaper::Blocked;
use super::*;
use std::collections::BTreeSet;

/// The lane's checkout in the fake world.
const CHECKOUT: &str = "/work/checkout";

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

/// Run the node to just before expiry, so the next fire is the first teardown fire.
fn to_just_before_expiry(lab: &mut Lab) {
    let effective = lab.lease().effective;
    let now = lab.p.backend.node_clock.now();
    lab.advance(effective - now - 1);
}

fn ops(lab: &Lab) -> Vec<String> {
    lab.p
        .backend
        .channel
        .requests
        .iter()
        .map(|(request, _)| request.op.clone())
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

fn with_evidence(request: &mut PlacementRequest) {
    request.outputs.push(DeclaredOutput {
        output_id: "evidence".to_owned(),
        path: "outputs/result.txt".to_owned(),
        kind: OutputKind::LargeEvidence,
    });
}

#[test]
fn every_attempt_uses_a_fresh_operation_id() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.lane_lease - policy.margin() + 5 * policy.poll_interval);
    let ops = ops(&lab);
    assert!(ops.len() >= 3, "several windows: {ops:?}");
    let unique: BTreeSet<_> = ops.iter().collect();
    assert_eq!(unique.len(), ops.len(), "an id is never called twice");
    for (index, op) in ops.iter().enumerate() {
        assert_eq!(*op, operation_id(INC, index as u64 + 1), "counted from 1");
    }
    assert_eq!(lab.node().sections.export.n, ops.len() as u64);
}

#[test]
fn the_operation_id_fits_the_owners_bound_and_the_prefix_matches_only_its_incarnation() {
    let longest = "x".repeat(64);
    let id = operation_id(&longest, u64::MAX);
    assert_eq!(id.len(), "export:".len() + 64 + ":".len() + 20);
    assert!(id.len() <= 512 && !id.chars().any(char::is_control));
    assert!(id.starts_with(&op_prefix(&longest)));
    assert!(!operation_id("inc-10", 1).starts_with(&op_prefix("inc-1")));
    assert!(!op_prefix("inc-1").contains("inc-10"));
}

#[test]
fn the_attempt_is_written_before_the_requiesce_and_the_call() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_just_before_expiry(&mut lab);
    // W1 persists, W1b fails: the attempt exists on disk and nothing was sent.
    lab.p.backend.faults.store_writes_before_failure = Some(1);
    lab.advance(lab.policy().poll_interval);
    let report = lab.p.backend.last_tick.clone().expect("a fire ran");
    assert_eq!(report.blocked, Some(Blocked::RowWriteFailed));
    let export = lab.node().sections.export;
    assert_eq!(export.n, 1);
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InFlight);
    assert_eq!(export.attempts[0].quiesced_at, None, "null until W1b");
    assert_eq!(lab.node().sections.teardown_phase, TeardownPhase::Quiescing);
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "the id never reached the channel"
    );
}

#[test]
fn a_failed_write_ends_the_tick_before_step_6_and_a_recorded_answer_is_never_persisted() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_just_before_expiry(&mut lab);
    // W1 and W1b persist; W2 fails after the call returned `exported`.
    lab.p.backend.faults.store_writes_before_failure = Some(2);
    lab.advance(lab.policy().poll_interval);
    let report = lab.p.backend.last_tick.clone().expect("a fire ran");
    assert_eq!(report.blocked, Some(Blocked::RowWriteFailed));
    assert_eq!(lab.p.backend.channel.calls, 1);
    let export = lab.node().sections.export;
    assert_eq!(
        export.state,
        ExportState::None,
        "Exported was never persisted"
    );
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InFlight);
    assert_eq!(lab.node().sections.teardown_phase, TeardownPhase::Exporting);
    assert!(lab.lane_bytes() > 0, "delete never started");
    // The next tick's W0 makes the leftover in-doubt and kills the call scope; a fresh window
    // opens under a fresh id, and the channel dedupes what it already holds.
    lab.advance(lab.policy().poll_interval);
    assert_eq!(lab.host().scope_kills(), 1);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "reaper-died"
    );
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(ops(&lab), [operation_id(INC, 1), operation_id(INC, 2)]);
}

#[test]
fn a_crash_at_each_point_between_w1_and_w2_opens_the_next_n() {
    for (writes, final_n) in [(0usize, 1u64), (1, 2), (2, 2)] {
        let mut lab = Lab::new();
        let _ = lab.est();
        lab.lane_works();
        to_just_before_expiry(&mut lab);
        lab.p.backend.faults.store_writes_before_failure = Some(writes);
        lab.advance(lab.policy().poll_interval);
        lab.advance(3 * lab.policy().poll_interval);
        let export = lab.node().sections.export;
        assert_eq!(export.state, ExportState::Exported, "after {writes} writes");
        assert_eq!(export.n, final_n, "after {writes} writes");
        let ops = ops(&lab);
        let unique: BTreeSet<_> = ops.iter().collect();
        assert_eq!(unique.len(), ops.len(), "no id is called twice: {ops:?}");
        assert_eq!(ops.last(), Some(&operation_id(INC, final_n)));
    }
}

#[test]
fn exported_is_durable_before_delete_starts_and_a_crash_after_it_resumes_delete_without_exporting()
{
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().make_delete_stick("/lane/inc-1/state");
    let policy = lab.policy();
    lab.advance(policy.lane_lease + HOUR);
    let node = lab.node();
    assert_eq!(node.sections.export.state, ExportState::Exported);
    assert_eq!(node.sections.teardown_disk, DiskState::DeletedUnverified);
    let calls = lab.p.backend.channel.calls;
    lab.advance(5 * policy.poll_interval);
    assert_eq!(
        lab.p.backend.channel.calls, calls,
        "the row says exported and deleting: the next fires never export again"
    );
}

#[test]
fn the_phase_becomes_exporting_at_w1b_and_deleting_at_the_exported_w2() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_just_before_expiry(&mut lab);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(lab.policy().poll_interval);
    let node = lab.node();
    assert_eq!(node.sections.teardown_phase, TeardownPhase::Exporting);
    assert_eq!(node.sections.export.state, ExportState::Partial);
    lab.p.backend.channel.refuse_all = None;
    lab.advance(lab.policy().poll_interval);
    assert_eq!(lab.node().sections.teardown_phase, TeardownPhase::TornDown);
}

#[test]
fn a_spent_receipt_allows_a_continuation_inside_the_same_window() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent = 1;
    let policy = lab.policy();
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_eq!(
        answers(&lab),
        [AttemptAnswer::SpentReceipt, AttemptAnswer::Exported]
    );
    let window = export.window.expect("a window");
    assert_eq!((window.first_n, window.last_n, window.calls), (1, 2, 2));
    assert_eq!(window.closed_as, Some(ClosedAs::Exported));
    assert_eq!(export.asks.spent.windows, 0, "the window closed exported");
    // The continuation re-presents the window's instants: one freeze, one quiesced_at.
    assert_eq!(
        lab.host().freezes(),
        1,
        "a continuation does not quiesce again"
    );
    let attempts = &export.attempts;
    assert_eq!(attempts[0].quiesced_at, attempts[1].quiesced_at);
    assert_eq!(attempts[0].evidence, attempts[1].evidence);
    assert_eq!(attempts[0].window_start, attempts[1].window_start);
}

#[test]
fn a_counter_k_behind_needs_ceil_k_plus_1_over_calls_windows() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    let k = 4_u32;
    lab.p.backend.channel.force_spent = k;
    lab.advance(policy.lane_lease + HOUR);
    let windows = (k + 1).div_ceil(policy.export_calls_per_window);
    assert_eq!(windows, 2);
    assert_eq!(lab.host().freezes(), windows, "each window quiesces again");
    assert_eq!(lab.node().sections.export.n, u64::from(k) + 1);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
}

#[test]
fn a_spent_error_is_recorded_apart_from_a_spent_receipt() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.force_spent_error = 1;
    lab.p.backend.channel.force_spent = 1;
    let policy = lab.policy();
    lab.advance(policy.lane_lease + HOUR);
    assert_eq!(
        answers(&lab)[..3],
        [
            AttemptAnswer::SpentError,
            AttemptAnswer::SpentReceipt,
            AttemptAnswer::Exported
        ]
    );
    let first = lab.node().sections.export.attempts[0].clone();
    assert_eq!(
        first.reason.unwrap().kind,
        "spent-error",
        "an anomaly, named"
    );
}

#[test]
fn a_spent_window_feeds_the_spent_counter_and_resets_the_refusal_counter() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    // Every call is spent for several windows; then the channel catches up.
    lab.p.backend.channel.force_spent = policy.export_calls_per_window * policy.spent_ask_after;
    to_just_before_expiry(&mut lab);
    lab.advance(policy.spent_ask_after as i64 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.asks.spent.windows, policy.spent_ask_after);
    assert!(
        export.asks.spent.raised,
        "one ask after spent_ask_after windows in a row"
    );
    assert_eq!(
        lab.p
            .backend
            .reports
            .iter()
            .flat_map(|(_, report)| &report.actions)
            .filter(|action| **action == Action::Ask("spent".to_owned()))
            .count(),
        1
    );
    assert_eq!(export.asks.refusal.count, 0);
    // The next window exports and resets the counter: asks never stop the retries.
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.asks.spent.windows, 0);
    assert!(!export.asks.spent.raised);
}

#[test]
fn a_clock_bound_refusal_closes_the_attempt_not_called_with_the_id_unspent_and_feeds_the_refusal_counter(
) {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    // The channel's own clock runs 301 s from the node's: every `at` is outside the bound.
    lab.p.backend.channel.skew = 301;
    to_just_before_expiry(&mut lab);
    lab.advance((policy.refusal_ask_after as i64 + 1) * policy.poll_interval);
    let export = lab.node().sections.export;
    assert!(answers(&lab).iter().all(|a| *a == AttemptAnswer::NotCalled));
    assert!(export
        .attempts
        .iter()
        .all(|a| a.reason.as_ref().unwrap().kind == "clock-bound"));
    assert_eq!(
        lab.p.backend.channel.calls, 0,
        "the CLI refused before the store was touched"
    );
    assert!(
        !lab.p.backend.channel.framed(&operation_id(INC, 1)),
        "the id is unspent"
    );
    assert_eq!(export.asks.refusal.reason.as_deref(), Some("clock"));
    assert!(
        export.asks.refusal.raised,
        "one ask after refusal_ask_after windows"
    );
    // The channel's clock recovers: the next window exports, and the retries had never stopped.
    lab.p.backend.channel.skew = 0;
    lab.advance(2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.asks.refusal.count, 0);
}

#[test]
fn a_wall_clock_step_back_during_capture_breaks_the_chain_and_calls_nothing() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    to_just_before_expiry(&mut lab);
    lab.p.backend.faults.capture_wall_step = -50;
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::NotCalled);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "clock-step"
    );
    assert_eq!(lab.p.backend.channel.calls, 0);
    assert_eq!(export.window.unwrap().closed_as, Some(ClosedAs::NotCalled));
}

#[test]
fn a_window_with_too_little_left_calls_nothing() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    let policy = lab.policy();
    // The wall clock jumps forward past the deadline while the monotonic one does not.
    lab.p.backend.faults.capture_wall_step = policy.quiesce + policy.export;
    to_just_before_expiry(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::NotCalled);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "window-spent"
    );
    assert_eq!(lab.p.backend.channel.calls, 0);
}

#[test]
fn each_window_quiesces_again_and_captures_after_its_own_t0() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_just_before_expiry(&mut lab);
    lab.advance(3 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert!(export.n >= 3);
    assert_eq!(
        u64::from(lab.host().freezes()),
        export.n,
        "one freeze per window"
    );
    for attempt in &export.attempts {
        let (q, c, at) = (
            attempt.quiesced_at.unwrap(),
            attempt.captured_at.unwrap(),
            attempt.at.unwrap(),
        );
        assert!(attempt.window_start <= q && q <= c && c <= at && at <= attempt.deadline);
        assert_eq!(
            attempt.deadline,
            attempt.window_start + policy.quiesce + policy.export,
            "every attempt's deadline is its own window start plus the budgets"
        );
    }
    let starts: BTreeSet<_> = export.attempts.iter().map(|a| a.window_start).collect();
    assert_eq!(
        starts.len(),
        export.attempts.len(),
        "each window has its own t0"
    );
}

#[test]
fn a_hung_call_is_abandoned_at_the_client_timeout_in_doubt_and_the_lock_released() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // The client timeout is the window's deadline less now: the quiesce budget is unspent here.
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export + 1;
    to_just_before_expiry(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "client-timeout"
    );
    assert_eq!(export.window.unwrap().closed_as, Some(ClosedAs::InDoubt));
    assert_eq!(
        export.state,
        ExportState::None,
        "an answer that came back late is not an answer"
    );
    assert_eq!(
        lab.p.backend.store().try_lock("a-later-holder"),
        Ok(true),
        "the lock was released"
    );
}

#[test]
fn the_wall_clock_stepping_back_cannot_stretch_the_window() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // The call takes longer than the window on the monotonic clock, while the wall clock is
    // stepped back by as much: only the monotonic clock may judge the client timeout.
    lab.p.backend.channel.export_takes = policy.quiesce + policy.export + 1;
    lab.p.backend.channel.clocks = vec![lab.p.backend.mono.clone()];
    lab.p.backend.channel.clocks_back = vec![lab.p.backend.node_clock.clone()];
    to_just_before_expiry(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::InDoubt);
}

#[test]
fn escaped_writer_in_a_window_closes_the_attempt_not_called_and_names_the_pids() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.host().spawn(777, false, &["/work/outputs"]);
    to_just_before_expiry(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let node = lab.node();
    let attempt = &node.sections.export.attempts[0];
    assert_eq!(attempt.answer, AttemptAnswer::NotCalled);
    let reason = attempt.reason.as_ref().unwrap();
    assert_eq!(reason.kind, "escaped-writer");
    assert_eq!(reason.detail, Some(serde_json::json!({ "pids": [777] })));
    assert_eq!(lab.p.backend.channel.calls, 0, "nothing was sent");
    assert_eq!(
        lab.p.backend.last_tick.clone().unwrap().blocked,
        Some(Blocked::Escaped(vec![777])),
        "an escaped process holding an outputs file blocks the export like any other"
    );
    assert!(lab.lane_bytes() > 0);
}

#[test]
fn the_stub_handoff_is_written_after_the_freeze_under_the_outputs_allocation_and_never_dirties_the_checkout(
) {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_just_before_expiry(&mut lab);
    // The warning marker is gone (the lane removed it): the stub is for a handoff that is absent.
    std::fs::remove_file(lab.host().disk("/work/outputs/handoff.md")).unwrap();
    lab.advance(lab.policy().poll_interval);
    let handoff = lab.host().disk("/work/outputs/handoff.md");
    assert_eq!(
        std::fs::read_to_string(handoff).unwrap(),
        "teardown: expiry"
    );
    assert!(lab.host().frozen());
    let request = &lab.p.backend.channel.requests[0].0;
    assert!(
        request.empty_rescue.is_some(),
        "a clean lane still proves an empty rescue: the stub is outside the checkout"
    );
    assert_eq!(
        request.slot_root, "/work",
        "the channel is handed the incarnation root"
    );
}

#[test]
fn a_clean_lane_that_wrote_its_own_handoff_still_proves_an_empty_rescue() {
    let mut lab = Lab::new();
    let _ = lab.est();
    to_just_before_expiry(&mut lab);
    lab.host().write_file("/work/outputs/handoff.md", 64);
    let before = std::fs::read(lab.host().disk("/work/outputs/handoff.md")).unwrap();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(lab.policy().poll_interval);
    let after = std::fs::read(lab.host().disk("/work/outputs/handoff.md")).unwrap();
    assert_eq!(
        before, after,
        "the stub is written only if the file is absent"
    );
    assert!(lab.p.backend.channel.requests[0].0.empty_rescue.is_some());
}

#[test]
fn a_failed_stub_write_closes_the_attempt_not_called() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.host().make_unwritable("/work/outputs/handoff.md");
    to_just_before_expiry(&mut lab);
    lab.advance(lab.policy().poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.attempts[0].answer, AttemptAnswer::NotCalled);
    assert_eq!(
        export.attempts[0].reason.as_ref().unwrap().kind,
        "stub-write"
    );
    assert_eq!(lab.p.backend.channel.calls, 0);
    lab.advance(lab.policy().poll_interval);
    assert_eq!(
        lab.node().sections.export.asks.refusal.reason.as_deref(),
        Some("stub")
    );
}

#[test]
fn a_staged_bundle_is_presented_again_only_when_the_whole_evidence_digest_matches() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 2);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_just_before_expiry(&mut lab);
    lab.advance(3 * policy.poll_interval);
    assert!(lab.node().sections.export.n >= 3);
    assert_eq!(
        lab.host().rescues_made(),
        1,
        "the same digest: the staged bundle is presented again"
    );
    // A stash entry changes the digest: the next window rebuilds.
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
    lab.advance(policy.poll_interval);
    assert_eq!(lab.host().rescues_made(), 2);
    // Another local ref changes it too.
    lab.host().set_git(
        CHECKOUT,
        &GitState {
            head: "head-1".to_owned(),
            upstream: "origin/main".to_owned(),
            unpushed: 2,
            stash: 1,
            refs: vec!["refs/heads/a".to_owned(), "refs/heads/b".to_owned()],
            ..GitState::default()
        },
    );
    lab.advance(policy.poll_interval);
    assert_eq!(lab.host().rescues_made(), 3);
    let request = &lab.p.backend.channel.requests[0].0;
    assert!(
        request.empty_rescue.is_none(),
        "a dirty lane sends a bundle, not the record"
    );
}

#[test]
fn the_evidence_excludes_the_rescue_path_and_marks_an_absent_output() {
    use super::super::host::NodeHost;
    let lab = Lab::new();
    let host = lab.host();
    host.write_file("/work/outputs/result.txt", 10);
    let outputs = request().outputs;
    let mut with_result = outputs.clone();
    with_result.push(DeclaredOutput {
        output_id: "evidence".to_owned(),
        path: "outputs/result.txt".to_owned(),
        kind: OutputKind::LargeEvidence,
    });
    let digest =
        |outs: &[DeclaredOutput]| host.evidence(CHECKOUT, "/work", outs, "outputs/rescue.bundle");
    let before = digest(&with_result);
    host.write_file("/work/outputs/rescue.bundle", 99);
    assert_eq!(
        before,
        digest(&with_result),
        "a staged bundle cannot change its own digest"
    );
    host.write_file("/work/outputs/result.txt", 11);
    assert_ne!(
        before,
        digest(&with_result),
        "a declared output is part of the evidence"
    );
    std::fs::remove_file(host.disk("/work/outputs/result.txt")).unwrap();
    assert_ne!(
        before,
        digest(&with_result),
        "an absent output is marked absent"
    );
}

#[test]
fn a_dirty_lane_exports_a_bundle_and_a_clean_lane_an_empty_record() {
    let mut clean = Lab::new();
    let _ = clean.est();
    clean.lane_works();
    clean.advance(clean.policy().lane_lease + HOUR);
    let export = clean.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.rescue, Some(RescueState::Empty));
    assert!(
        export.receipts.iter().all(|r| r.output_id != "rescue"),
        "a clean lane needs no receipt for the rescue"
    );

    let mut bundled = Lab::new();
    let _ = bundled.est();
    bundled.lane_works();
    dirty(&bundled, 3);
    bundled.advance(bundled.policy().lane_lease + HOUR);
    let export = bundled.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert_eq!(export.rescue, Some(RescueState::Present));
    assert!(export.receipts.iter().any(|r| r.output_id == "rescue"));
    assert!(export.receipts.iter().all(|r| r.destination.off_node()));
    assert_eq!(bundled.host().rescues_made(), 1);
}

#[test]
fn a_missing_declared_output_is_a_partial_that_never_deletes_and_keeps_retrying() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    // The lane never wrote its declared evidence file.
    lab.advance(policy.lane_lease - policy.margin() + 3 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Partial);
    assert!(export
        .remaining
        .iter()
        .any(|r| r.output_id.as_deref() == Some("evidence") && r.name == "output-missing"));
    assert!(
        lab.lane_bytes() > 0,
        "nothing is deleted until the export is whole"
    );
    assert!(export.n >= 3, "retried every fire, each under a fresh id");
    // The lane writes it late: the next window exports.
    lab.host().write_file("/work/outputs/result.txt", 128);
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn a_destination_on_the_node_is_a_partial_and_never_authorizes_delete() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    // A configuration the preflight would refuse, reached with that check off: the receipt check
    // is the second line of defence.
    lab.p.checks = Checks::without(Check::OutputsDestination);
    lab.p.backend.set_channel_config(ChannelConfig {
        cold_home: ColdHome::Local {
            cold_root: "/cold".to_owned(),
        },
        manifold_client: false,
    });
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    lab.advance(policy.lane_lease + HOUR);
    let export = lab.node().sections.export;
    assert_ne!(export.state, ExportState::Exported);
    assert!(export
        .remaining
        .iter()
        .any(|r| r.name == "destination-on-node" && r.output_id.as_deref() == Some("evidence")));
    assert!(
        export.receipts.is_empty(),
        "an on-node entry is never added to the receipts"
    );
    assert!(
        lab.lane_bytes() > 0,
        "a clean lane with a local-only output never deletes"
    );
}

#[test]
fn an_exported_entry_with_a_wrong_hash_is_a_receipt_mismatch_and_not_added() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.lie_hash = true;
    lab.advance(policy.lane_lease - policy.margin() + 2 * policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Partial);
    assert!(export
        .remaining
        .iter()
        .all(|r| r.name == "receipt-mismatch"));
    assert!(export.receipts.is_empty());
    assert_eq!(
        export.attempts.last().unwrap().answer,
        AttemptAnswer::Partial,
        "an exported answer that fails the check is a partial one"
    );
    // The lie stops: the next window exports.
    lab.p.backend.channel.lie_hash = false;
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
}

#[test]
fn the_receipt_check_uses_the_current_answer_alone() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.establish_with(with_evidence).expect("establishes");
    lab.host().write_file("/work/outputs/result.txt", 128);
    to_just_before_expiry(&mut lab);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.poll_interval);
    // The first window's objects landed (the handoff stub, the evidence), then every one of them
    // is pruned from the destination; the next window re-lands them and is judged on its own.
    lab.p.backend.channel.refuse_all = None;
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(export.state, ExportState::Exported);
    assert!(!export.receipts.is_empty());
}

#[test]
fn stranded_outputs_are_not_deleted_and_the_label_changes_once_at_the_horizon() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(policy.lane_lease - policy.margin() + 3 * policy.poll_interval);
    assert_eq!(
        lab.node().sections.export.state,
        ExportState::Partial,
        "before the horizon"
    );
    let horizon = lab.lease().horizon();
    let now = lab.p.backend.node_clock.now();
    lab.advance(horizon - now + 2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Stranded);
    assert!(lab.lane_bytes() > 0, "the reaper does not delete even then");
    assert_eq!(
        lab.p
            .backend
            .reports
            .iter()
            .flat_map(|(_, report)| &report.actions)
            .filter(|action| **action == Action::Stranded)
            .count(),
        1,
        "the label changes once"
    );
    assert_ne!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn stranded_retries_follow_the_cadence_measured_from_the_persisted_window_start() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    let horizon = lab.lease().horizon();
    let now = lab.p.backend.node_clock.now();
    lab.advance(horizon - now + 2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Stranded);
    // Walk one fire at a time through two and a half cadences. A window opens at the first fire
    // on or after `window.start + stranded_retry`, measured from the start the row persisted,
    // and at no other; every fire in between still writes the row.
    let window_start = |lab: &Lab| lab.node().sections.export.window.as_ref().unwrap().start;
    let mut start = window_start(&lab);
    let mut revision = lab.node().sections.observation.node_revision;
    let mut last_fire = lab.node().reaper.last_fire;
    let mut opened = 0;
    for _ in 0..(5 * policy.stranded_retry / policy.poll_interval / 2) {
        let n = lab.node().sections.export.n;
        lab.advance(policy.poll_interval);
        let now = lab.p.backend.node_clock.now();
        let node = lab.node();
        assert!(
            node.reaper.last_fire > last_fire,
            "every fire is recorded, window or not"
        );
        assert!(
            node.sections.observation.node_revision > revision,
            "every fire writes the row"
        );
        last_fire = node.reaper.last_fire;
        revision = node.sections.observation.node_revision;
        let next = node.sections.export.window.as_ref().unwrap().start;
        if next != start {
            opened += 1;
            assert!(
                next - start >= policy.stranded_retry,
                "a window opened {} s after the last began",
                next - start
            );
            assert!(
                next - start < policy.stranded_retry + policy.poll_interval,
                "and at the first fire that could: {} s",
                next - start
            );
            assert_eq!(next, now, "its t0 is that fire's reading");
            assert_eq!(node.sections.export.n, n + 1, "one attempt, refused");
            start = next;
        } else {
            assert_eq!(node.sections.export.n, n, "no window between retries");
        }
        assert_eq!(node.sections.export.state, ExportState::Stranded);
    }
    assert_eq!(opened, 2, "two windows in two and a half cadences");
}

#[test]
fn partial_answers_after_stranding_leave_the_label_alone_and_only_exported_replaces_it() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    let horizon = lab.lease().horizon();
    let now = lab.p.backend.node_clock.now();
    lab.advance(horizon - now + policy.stranded_retry + 2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Stranded);
    lab.p.backend.channel.refuse_all = None;
    lab.advance(policy.stranded_retry + 2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
    assert_eq!(
        lab.node().sections.teardown_disk,
        DiskState::DeletedVerified
    );
}

#[test]
fn a_swept_or_refused_incarnation_opens_no_window_and_is_never_stranded() {
    let mut lab = Lab::new();
    lab.crash_before_bind();
    let policy = lab.policy();
    lab.advance(policy.lane_lease + 2 * HOUR);
    let node = lab.node();
    assert!(node.swept);
    assert_eq!(node.sections.export.n, 0);
    assert_eq!(node.sections.export.state, ExportState::None);
    assert_eq!(lab.p.backend.channel.calls, 0);
}

#[test]
fn attempt_detail_is_bounded_to_the_policy_number_and_older_ids_derive_from_n() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    to_just_before_expiry(&mut lab);
    lab.advance((policy.export_attempt_detail as i64 + 4) * policy.poll_interval);
    let export = lab.node().sections.export;
    assert!(export.n > u64::from(policy.export_attempt_detail));
    assert_eq!(export.attempts.len(), policy.export_attempt_detail as usize);
    assert_eq!(export.attempts.last().unwrap().n, export.n);
    let oldest = export.attempts[0].n;
    assert_eq!(
        oldest,
        export.n - u64::from(policy.export_attempt_detail) + 1
    );
    assert_eq!(
        operation_id(INC, oldest - 1),
        format!("export:inc-1:{}", oldest - 1)
    );
}

#[test]
fn the_refusal_counter_changes_reason_and_a_request_level_code_feeds_it() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    lab.lane_works();
    // `rescue-missing` is a request-level refusal: the bundle cannot be built.
    dirty(&lab, 1);
    lab.host().make_bundle_fail(true);
    to_just_before_expiry(&mut lab);
    lab.advance(2 * policy.poll_interval);
    let asks = lab.node().sections.export.asks;
    assert_eq!(asks.refusal.reason.as_deref(), Some("rescue-missing"));
    assert!(asks.refusal.count >= 2);
    // The lane's rescue becomes buildable: a window that exports resets the counter.
    lab.host().make_bundle_fail(false);
    lab.advance(2 * policy.poll_interval);
    assert_eq!(lab.node().sections.export.asks.refusal.count, 0);
    assert_eq!(lab.node().sections.export.state, ExportState::Exported);
}

#[test]
fn rescue_missing_leaves_the_slot_standing_and_is_reported() {
    let mut lab = Lab::new();
    let policy = lab.policy();
    let _ = lab.est();
    dirty(&lab, 1);
    lab.host().make_bundle_fail(true);
    to_just_before_expiry(&mut lab);
    lab.advance(policy.poll_interval);
    let export = lab.node().sections.export;
    assert_eq!(
        export.rescue, None,
        "a partial answer leaves the rescue alone: `missing` is the refused row's"
    );
    assert!(export
        .remaining
        .iter()
        .any(|r| r.name == "rescue-missing" && r.output_id.is_none()));
    assert_ne!(export.state, ExportState::Exported);
    assert!(
        lab.lane_bytes() > 0,
        "a lane with no rescue cannot be deleted"
    );
}

#[test]
fn rescue_touches_no_branch() {
    let mut lab = Lab::new();
    let _ = lab.est();
    lab.lane_works();
    dirty(&lab, 2);
    let before = std::fs::read(lab.host().disk("/work/checkout/.fake-git.json")).unwrap();
    to_just_before_expiry(&mut lab);
    lab.p.backend.channel.refuse_all = Some("down".to_owned());
    lab.advance(lab.policy().poll_interval);
    assert_eq!(lab.host().rescues_made(), 1);
    let after = std::fs::read(lab.host().disk("/work/checkout/.fake-git.json")).unwrap();
    assert_eq!(
        before, after,
        "the checkout's refs and status are untouched"
    );
}
