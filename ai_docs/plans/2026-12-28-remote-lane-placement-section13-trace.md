# Remote lane placement: section 13 traceability

Design: [`2026-12-28-remote-lane-placement.md`](2026-12-28-remote-lane-placement.md), section 13, at
revision 17. The placement module under `rs/agentctl/src/placement/` is test-only (`#[cfg(test)]`).

Every one of the 236 test names in the design's proof plan is accounted for here, in the design's
order. **verbatim** means a test of exactly that name exists and asserts its own clauses of it; where
a clause lives in another test, that companion is cited after it. **mapped** means
the design's name is wider or differently cut than the tests, which are named in the fourth column
and together assert every clause of it; no test was renamed. A name that reaches a real backend
carries a named limit (L1 to L6 below) beside the tests that prove its fake-side clauses.

236 names: 202 verbatim, 34 mapped; 5 of them carry a named limit.

This table is checked by a test: `the_section13_table_names_every_design_name_and_cites_only_real_tests`
(in `trace_tests.rs`) reads this file and the design, and fails when a design name is missing from
the table or out of the design's order, a cited test does not exist, is `#[ignore]`d or is not in the
file the table says, a verbatim row does not cite the test of its own name first, or a limit it names
is not defined below. **It checks the accounting, not the coverage:** it cannot tell that a cited test
asserts a clause its name states. That is judged by reading the tests. A battery of single edits to
the production code, each of which must turn a named test red, is run against the module and listed
in the hand-off; it is a sample taken to see that cited tests can fail, not a claim that every
behaviour change was tried, and some bodies below are known to leave mutants alive.

## Named limits

The fake stops where a real backend starts. These are not gaps in the state machine, which the
fake exercises; each is a thing only a real node or a real service can show.

- **L1, Modelled children, and the host steps that take no limit.** The host, channel and journal traits each carry the monotonic seconds a step has left, for five host steps (freeze, delete, measure-to-verify, bundle build and the output read), the export call, the harvest put and the listing; the bounded forms have no default, so a host that forgets one does not compile. The fake models a hung step as one that runs past that limit; the reaper (and the channel and journal clients) abandon it there, the tests count the abandonments, the kill of the call scope and the release of the lock, and nothing the step was not allowed to finish is judged as if it had. Killing a real child process, preempting a step that does not return, and bounding a real lock hold are the real backend's. **The other host steps are unbounded:** the holders read, the git facts, the evidence digest, the bundle-hash reread and the allocation measurement take no limit, so a real host that hangs in one hangs the tick, and `FakeHost` itself answers its five bounded forms by running the unbounded ones; only `TimedHost` gives a step a duration.
- **L2, Typed fake, not the CLI.** The fake channel and the fake git are typed. Parsing the `mb` CLI's exit codes and error text into the taxonomy, and the contents of a real git bundle (ref and stash commit ids, file modes, the bytes of untracked files), are the real backend's. The fake varies the evidence digest through head, upstream, unpushed commits, a tracked change, the size of the untracked bytes, the stash, and the list of unpushed refs (one, a different one, two), one at a time, and reads the bundle it built. The untracked files are a byte count in the fake: that two different untracked files of the same size read alike is real git's to show, and so is every commit id and mode.
- **L3, Census inputs the fake does not build.** The census can hold an unattributed row and counts its bytes on the disk axis (keyed by machine and path), but the fake never discovers one: walking a pool for trees no declaration claims, and naming what owns them, is the real backend's. The sum over the census, `CensusRows::disk_occupancy`, answers only when every row file parsed and otherwise names the rows it could not read; a consumer that admits on it is the admission design's, which this slice does not build.
- **L4, Durability is recorded, not forced.** The fake's stores (the node's files and the coordinator's row store, which `Placement::new` builds `without_sync()`) record the order of their durability calls in a `SyncLog` and do not call `fsync`; the store's own unit tests run the real calls under a counting layer and a failing one, for files, directories, links, removals and the lock. The coordinator store in this slice therefore does not sync, and the packet says so. A verb that fails to release the incarnation lock is not reported on the verb that caused it (its answer stands) and shows as a busy lock on the next one; a real flock is released by the kernel and cannot fail to be.
- **L5, One writer per inbox.** Request numbers are issued once within a process (the counter is written before the request and the file is created exclusively). The kind is part of the file name, so two processes that read the same counter can each create a different-kind file under one number; both apply, in name order after the number. The coordinator is the only writer and a lane cannot write the inbox across the contract boundary, so the fake does not serialize writers across processes. A counter that is not a number refuses the request.
- **L6, What the chain authenticates.** The chain shows that the contract files read, at every census pass and every fire, as the reaper last wrote them (or as it staged them, when a tick died between writing the row and writing the lease: the link is kept beside the chain until the lease has landed, and a link whose lease never landed is dropped), and that the head is the digest of those files over the link before it. It does not authenticate earlier transitions, and a lane that puts back the lease the reaper wrote one write ago is indistinguishable from the reaper. Under an accident-only boundary the boundary, not the chain, is what keeps a lane from writing; the chain is tamper evidence for the cases it can see.

## Design delta to propose

- **D1, `destination-unreadable` reading source.** `ReconSource::DestinationUnreadable` (serialized `destination-unreadable`) is a reading source the design does not name: it is what the final reading says when the journal destination could not be listed at all after `harvest_grace`, which is neither `no-harvest` (a listing that showed no copy) nor `unreadable-copy` (copies that were listed and none parses). Proposed for the next design revision; the ask rule it follows is design note N2.

## Design notes

Two places where the design answers a question two ways or not at all. Code cannot settle either;
each says what the fake does and the wording that would settle it.

- **N1, The node credential's object prefix.** In revision 17, the `ColdHome::Manifold { bucket, prefix }` of section 3 (design line 150) puts objects at `<bucket>/<prefix>/<sha256>`: one configured prefix, objects content-addressed, so that two incarnations holding the same bytes hold one object. The credentials paragraph of section 5 (design line 473) says the node credential is scoped to "that incarnation's salvage quota and object prefix". Both cannot hold: with one shared object prefix there is no per-incarnation object prefix, and a per-incarnation sub-prefix (`<prefix>/<incarnation>/<sha256>`) would give up the deduplication the key shape was chosen for. Code cannot settle a question the design answers two ways. **What the fake does:** the credential is bound to the incarnation by its assignment and slot root and to the one configured object prefix, so it can write any object under the shared prefix and cannot reach the journal prefix, which the preflight keeps disjoint from it. **Proposed wording:** scope the credential to "the configured object prefix and this incarnation's assignment", say that a node can create objects anywhere under the shared prefix, and keep the per-incarnation scope for the quota and the journal.
- **N2, The ask when the destination cannot be listed.** The reconciliation precedence (copy exists: ask; swept or refused: none; teardown observed or `E` passed: ask; else none) is stated for a reading that is `unread` because no copy parses. It does not say what the reading is when the destination cannot be listed at all, so that nothing can be said of whether a copy exists. **What the fake does:** that final reading is D1's `destination-unreadable`, and it asks unless the node says it swept or refused the incarnation, because the absence of a copy is unproven and teardown may have begun. Reading it as `no-harvest` instead would follow rules (3) and (4) and could stay silent for a lane whose export began and whose destination has been down since. **Proposed wording:** add the case to the precedence ("a destination that cannot be listed is treated as a copy that may exist: rule (2) still excuses a swept or refused row, and every other row asks").

## Table

| # | Design name | Status | Tests that assert all of it | Limit |
|---|---|---|---|---|
| 1 | `preflight_refuses_unreported_expiry` | verbatim | `preflight_refuses_unreported_expiry` (tests) |  |
| 2 | `preflight_refuses_ceiling_only_expiry` | verbatim | `preflight_refuses_ceiling_only_expiry` (tests) |  |
| 3 | `preflight_refuses_without_fence` | verbatim | `preflight_refuses_without_fence` (tests) |  |
| 4 | `preflight_refuses_process_group_fence` | verbatim | `preflight_refuses_process_group_fence` (tests) |  |
| 5 | `preflight_refuses_without_node_credential` | verbatim | `preflight_refuses_without_node_credential` (tests) |  |
| 6 | `preflight_refuses_without_contract_headroom` | verbatim | `preflight_refuses_without_contract_headroom` (tests) |  |
| 7 | `preflight_refuses_nonpersistent_scheduler` | verbatim | `preflight_refuses_nonpersistent_scheduler` (tests) |  |
| 8 | `preflight_refuses_public_repo_without_egress` | verbatim | `preflight_refuses_public_repo_without_egress` (tests) |  |
| 9 | `preflight_refuses_a_channel_without_the_listing` | verbatim | `preflight_refuses_a_channel_without_the_listing` (trace_tests) |  |
| 10 | `preflight_refuses_a_destination_on_the_node` | verbatim | `preflight_refuses_a_destination_on_the_node` (trace_tests) |  |
| 11 | `preflight_refuses_without_a_journal_harvest` | verbatim | `preflight_refuses_without_a_journal_harvest` (trace_tests) |  |
| 12 | `identity_denied_tombstones_the_intent_row` | verbatim | `identity_denied_tombstones_the_intent_row` (tests) |  |
| 13 | `over_cap_refuses_with_nothing_reserved` | verbatim | `over_cap_refuses_with_nothing_reserved` (tests) |  |
| 14 | `short_grant_after_create_keeps_the_row_and_the_cap_slot` | verbatim | `short_grant_after_create_keeps_the_row_and_the_cap_slot` (tests) |  |
| 15 | `grant_without_expiry_after_create_keeps_the_row` | verbatim | `grant_without_expiry_after_create_keeps_the_row` (tests) |  |
| 16 | `unknown_reservation_counts_against_the_cap` | verbatim | `unknown_reservation_counts_against_the_cap` (tests) |  |
| 17 | `unknown_reservation_is_reconciled_each_pass` | verbatim | `unknown_reservation_is_reconciled_each_pass` (tests) |  |
| 18 | `ceiling_absent_starts_doubt_at_the_guarantee` | verbatim | `ceiling_absent_starts_doubt_at_the_guarantee` (tests) |  |
| 19 | `refuses_when_never_ready` | verbatim | `refuses_when_never_ready` (tests) |  |
| 20 | `refuses_build_mismatch` | verbatim | `refuses_build_mismatch` (tests) |  |
| 21 | `refuses_wrong_checkout_at_probe` | verbatim | `refuses_wrong_checkout_at_probe` (tests) |  |
| 22 | `refuses_checkout_larger_than_the_slot` | verbatim | `refuses_checkout_larger_than_the_slot` (tests) |  |
| 23 | `refuses_when_reaper_absent_before_any_slot` | verbatim | `refuses_when_reaper_absent_before_any_slot` (tests) |  |
| 24 | `refuses_unbound_working_directory` | verbatim | `refuses_unbound_working_directory` (tests) |  |
| 25 | `refuses_a_request_the_pool_cannot_fit_with_arithmetic` | verbatim | `refuses_a_request_the_pool_cannot_fit_with_arithmetic` (tests) |  |
| 26 | `unproven_pool_is_ledger_only` | verbatim | `unproven_pool_is_ledger_only` (tests) |  |
| 27 | `observe_only_without_a_reason_fails_to_load` | verbatim | `observe_only_without_a_reason_fails_to_load` (census) |  |
| 28 | `no_input_precedes_the_contract` | verbatim | `no_input_precedes_the_contract` (tests) |  |
| 29 | `session_is_created_with_no_prompt` | verbatim | `session_is_created_with_no_prompt` (tests) |  |
| 30 | `no_lane_created_bytes_before_the_timer` | verbatim | `no_lane_created_bytes_before_the_timer` (tests) |  |
| 31 | `oversize_adopted_checkout_is_recorded_on_the_refused_held_row_and_raises_counted_above_face` | verbatim | `oversize_adopted_checkout_is_recorded_on_the_refused_held_row_and_raises_counted_above_face` (tests) |  |
| 32 | `adopted_checkout_is_in_the_manifest` | verbatim | `adopted_checkout_is_in_the_manifest` (tests) |  |
| 33 | `goal_landed_orientation_failed_is_represented` | verbatim | `goal_landed_orientation_failed_is_represented` (tests) |  |
| 34 | `orientation_waits_for_the_input_it_follows` | verbatim | `orientation_waits_for_the_input_it_follows` (tests) |  |
| 35 | `goal_is_confirmed_by_state_not_history` | verbatim | `goal_is_confirmed_by_state_not_history` (tests) |  |
| 36 | `retry_uses_the_same_key` | verbatim | `retry_uses_the_same_key` (tests) |  |
| 37 | `crash_inside_each_verb_leaves_no_uncounted_bytes` | verbatim | `crash_inside_each_verb_leaves_no_uncounted_bytes` (tests) |  |
| 38 | `crash_during_reserve_leaves_intent_row_counted` | verbatim | `crash_during_reserve_leaves_intent_row_counted` (tests) |  |
| 39 | `crash_mid_slot_creation_deletes_by_manifest` | verbatim | `crash_mid_slot_creation_deletes_by_manifest` (tests) |  |
| 40 | `crash_mid_export_never_reuses_an_id_and_the_next_window_exports_again` | mapped | `a_crash_at_each_point_between_w1_and_w2_opens_the_next_n` (export_tests), `a_leftover_in_flight_becomes_in_doubt_at_w0_and_the_call_scope_is_killed` (trace_tests) |  |
| 41 | `crash_in_unwind_window_is_swept` | verbatim | `crash_in_unwind_window_is_swept` (tests) |  |
| 42 | `never_live_slot_is_swept_without_quiesce_or_export` | verbatim | `never_live_slot_is_swept_without_quiesce_or_export` (tests) |  |
| 43 | `expiry_with_no_coordinator_alive` | verbatim | `expiry_with_no_coordinator_alive` (tests) |  |
| 44 | `tick_returns_next_fire_and_the_inbox_is_polled` | verbatim | `tick_returns_next_fire_and_the_inbox_is_polled` (tests) |  |
| 45 | `early_stop_runs_the_same_timeline` | verbatim | `early_stop_runs_the_same_timeline` (tests) |  |
| 46 | `renewal_is_read_by_the_next_fire_and_acknowledged` | verbatim | `renewal_is_read_by_the_next_fire_and_acknowledged` (tests) |  |
| 47 | `renewal_is_rechecked_at_apply` | verbatim | `renewal_is_rechecked_at_apply` (tests) |  |
| 48 | `renewal_after_teardown_is_refused` | verbatim | `renewal_after_teardown_is_refused` (tests) |  |
| 49 | `clock_step_beyond_the_allowance_moves_effective_by_revision` | verbatim | `clock_step_beyond_the_allowance_moves_effective_by_revision` (tests) |  |
| 50 | `early_disappearance_reconciles_the_channel` | verbatim | `early_disappearance_reconciles_the_channel` (reconcile_tests) |  |
| 51 | `reboot_keeps_identity_and_the_scheduler_fires_again` | verbatim | `reboot_keeps_identity_and_the_scheduler_fires_again` (tests) |  |
| 52 | `stop_writes_a_request_and_waits_a_bounded_time` | verbatim | `stop_writes_a_request_and_waits_a_bounded_time` (tests) |  |
| 53 | `coordinator_never_writes_node_sections` | verbatim | `coordinator_never_writes_node_sections` (tests) |  |
| 54 | `teardown_starts_once_when_timer_and_stop_race` | verbatim | `teardown_starts_once_when_timer_and_stop_race` (tests) |  |
| 55 | `unwind_after_arming_is_the_reapers_work` | verbatim | `unwind_after_arming_is_the_reapers_work` (tests) |  |
| 56 | `contract_and_node_row_survive_until_gone` | verbatim | `contract_and_node_row_survive_until_gone` (tests) |  |
| 57 | `begin_marker_ends_sweep_eligibility` | verbatim | `begin_marker_ends_sweep_eligibility` (tests) |  |
| 58 | `sweep_is_terminal_against_late_establish_verbs` | verbatim | `sweep_is_terminal_against_late_establish_verbs` (tests) |  |
| 59 | `crash_between_a_landed_brief_and_any_mark_is_not_swept` | verbatim | `crash_between_a_landed_brief_and_any_mark_is_not_swept` (tests) |  |
| 60 | `slow_coordinator_crossing_sweep_after_sees_refusal_not_orphan_bytes` | verbatim | `slow_coordinator_crossing_sweep_after_sees_refusal_not_orphan_bytes` (tests) |  |
| 61 | `scheduler_fires_up_to_a_poll_interval_late_inside_the_margin` | verbatim | `scheduler_fires_up_to_a_poll_interval_late_inside_the_margin` (tests) |  |
| 62 | `skew_includes_one_poll_interval_and_a_margin_without_it_is_refused` | verbatim | `skew_includes_one_poll_interval_and_a_margin_without_it_is_refused` (lease) |  |
| 63 | `ticks_are_single_flight_and_a_crashed_holder_does_not_wedge_the_next` | verbatim | `ticks_are_single_flight_and_a_crashed_holder_does_not_wedge_the_next` (tests) |  |
| 64 | `node_verbs_hold_the_incarnation_lock_for_their_whole_run` | verbatim | `node_verbs_hold_the_incarnation_lock_for_their_whole_run` (tests) |  |
| 65 | `sweep_interleaved_inside_create_slot_cannot_leave_bytes` | verbatim | `sweep_interleaved_inside_create_slot_cannot_leave_bytes` (tests) |  |
| 66 | `begin_without_acknowledgement_sends_no_input_and_the_lease_runs` | verbatim | `begin_without_acknowledgement_sends_no_input_and_the_lease_runs` (tests) |  |
| 67 | `begin_retry_is_idempotent` | verbatim | `begin_retry_is_idempotent` (tests) |  |
| 68 | `swept_incarnation_keeps_converging_to_zero` | verbatim | `swept_incarnation_keeps_converging_to_zero` (tests) |  |
| 69 | `both_credentials_outlive_the_horizon_and_the_fake_enforces_their_expiry` | verbatim | `both_credentials_outlive_the_horizon_and_the_fake_enforces_their_expiry` (adapter_tests) |  |
| 70 | `every_attempts_deadline_is_its_own_window_start_plus_the_quiesce_and_export_budgets` | mapped | `each_window_quiesces_again_and_captures_after_its_own_t0` (export_tests), `a_continuation_never_captures_again_and_every_attempts_deadline_is_its_own_windows` (trace_tests) |  |
| 71 | `not_sent_is_never_retried_before_its_prerequisite` | verbatim | `not_sent_is_never_retried_before_its_prerequisite` (tests) |  |
| 72 | `goal_landed_orientation_failed_is_a_live_lane` | verbatim | `goal_landed_orientation_failed_is_a_live_lane` (tests) |  |
| 73 | `worst_case_lateness_step_and_full_budgets_end_by_the_horizon` | verbatim | `worst_case_lateness_step_and_full_budgets_end_by_the_horizon` (tests) |  |
| 74 | `a_tick_does_every_due_phase_before_it_releases_the_lock` | verbatim | `a_tick_does_every_due_phase_before_it_releases_the_lock` (tests) |  |
| 75 | `next_fire_is_always_in_the_future` | verbatim | `next_fire_is_always_in_the_future` (tests) |  |
| 76 | `swept_or_refused_runs_only_manifest_convergence` | verbatim | `swept_or_refused_runs_only_manifest_convergence` (tests) |  |
| 77 | `stop_for_a_never_begun_incarnation_is_a_refuse` | verbatim | `stop_for_a_never_begun_incarnation_is_a_refuse` (tests) |  |
| 78 | `begin_beside_a_due_teardown_is_rejected_with_teardown_due` | verbatim | `begin_beside_a_due_teardown_is_rejected_with_teardown_due` (tests) |  |
| 79 | `begin_then_stop_in_one_inbox_is_not_accepted_for_delivery` | verbatim | `begin_then_stop_in_one_inbox_is_not_accepted_for_delivery` (tests) |  |
| 80 | `inbox_applies_in_sequence_order_not_directory_order` | verbatim | `inbox_applies_in_sequence_order_not_directory_order` (tests) |  |
| 81 | `warning_is_written_in_the_phase_step` | verbatim | `warning_is_written_in_the_phase_step` (tests) |  |
| 82 | `begin_applied_before_the_sweep_decision_saves_the_lane` | verbatim | `begin_applied_before_the_sweep_decision_saves_the_lane` (tests) |  |
| 83 | `begin_after_swept_is_rejected_with_a_typed_reason_and_ends_establish_at_once` | verbatim | `begin_after_swept_is_rejected_with_a_typed_reason_and_ends_establish_at_once` (tests) |  |
| 84 | `renewal_applied_in_a_tick_governs_that_ticks_expiry_decision` | verbatim | `renewal_applied_in_a_tick_governs_that_ticks_expiry_decision` (tests) |  |
| 85 | `lane_cannot_write_the_contract_under_other_uid` | verbatim | `lane_cannot_write_the_contract_under_other_uid` (tests) |  |
| 86 | `accident_boundary_flags_tamper_against_the_anchor` | verbatim | `accident_boundary_flags_tamper_against_the_anchor` (tests) |  |
| 87 | `a_full_lane_pool_cannot_block_the_reapers_writes` | verbatim | `a_full_lane_pool_cannot_block_the_reapers_writes` (tests) |  |
| 88 | `quiesce_freezes_the_lane_cgroup_and_accepts_frozen_holders` | verbatim | `quiesce_freezes_the_lane_cgroup_and_accepts_frozen_holders` (tests) |  |
| 89 | `escaped_writer_blocks_export_and_is_named` | verbatim | `escaped_writer_blocks_export_and_is_named` (tests) |  |
| 90 | `halt_never_precedes_export` | verbatim | `halt_never_precedes_export` (tests) |  |
| 91 | `unreachable_node_stop_does_not_halt` | verbatim | `unreachable_node_stop_does_not_halt` (tests) |  |
| 92 | `lease_arithmetic_properties` | verbatim | `lease_arithmetic_properties` (lease) |  |
| 93 | `timeline_matches_the_worked_example` | verbatim | `timeline_matches_the_worked_example` (lease) |  |
| 94 | `export_three_answers` | verbatim | `export_three_answers` (channel_tests) |  |
| 95 | `retry_is_a_fresh_window_that_carries_its_own_rescue` | verbatim | `retry_is_a_fresh_window_that_carries_its_own_rescue` (trace_tests) |  |
| 96 | `every_attempt_uses_a_fresh_operation_id` | verbatim | `every_attempt_uses_a_fresh_operation_id` (export_tests) |  |
| 97 | `the_attempt_is_written_before_the_requiesce_and_the_call` | verbatim | `the_attempt_is_written_before_the_requiesce_and_the_call` (export_tests) |  |
| 98 | `a_leftover_in_flight_becomes_in_doubt_at_w0_and_the_call_scope_is_killed` | verbatim | `a_leftover_in_flight_becomes_in_doubt_at_w0_and_the_call_scope_is_killed` (trace_tests) |  |
| 99 | `a_crash_at_each_point_between_w1_and_w2_opens_the_next_n` | verbatim | `a_crash_at_each_point_between_w1_and_w2_opens_the_next_n` (export_tests) |  |
| 100 | `exported_is_durable_before_delete_starts_and_a_crash_after_it_resumes_delete_without_exporting` | verbatim | `exported_is_durable_before_delete_starts_and_a_crash_after_it_resumes_delete_without_exporting` (export_tests) |  |
| 101 | `a_failed_write_ends_the_tick_before_step_6` | verbatim | `a_failed_write_ends_the_tick_before_step_6` (trace_tests) |  |
| 102 | `the_phase_becomes_exporting_at_w1b` | mapped | `the_phase_becomes_exporting_at_w1b_and_deleting_at_the_exported_w2` (export_tests) |  |
| 103 | `a_reused_id_is_spent_whatever_the_first_attempt_answered` | verbatim | `a_reused_id_is_spent_whatever_the_first_attempt_answered` (channel_tests) |  |
| 104 | `the_spent_fingerprint_ignores_t0_at_and_deadline_and_covers_commit_owner_expiry_rescue_slot_root_declarations_assignment_actor_and_claim_generation` | verbatim | `the_spent_fingerprint_ignores_t0_at_and_deadline_and_covers_commit_owner_expiry_rescue_slot_root_declarations_assignment_actor_and_claim_generation` (channel_tests) |  |
| 105 | `expires_at_is_pinned_for_the_incarnation_and_a_recomputed_one_turns_spent_into_the_general_error` | verbatim | `expires_at_is_pinned_for_the_incarnation_and_a_recomputed_one_turns_spent_into_the_general_error` (trace_tests) |  |
| 106 | `a_spent_receipt_and_a_spent_error_are_recorded_apart` | mapped | `a_spent_error_is_recorded_apart_from_a_spent_receipt` (export_tests) |  |
| 107 | `a_continuation_is_allowed_by_the_spent_w2_and_checked_just_before_its_w1b_on_the_at_it_writes` | verbatim | `a_continuation_is_allowed_by_the_spent_w2_and_checked_just_before_its_w1b_on_the_at_it_writes` (trace_tests) |  |
| 108 | `a_continuation_that_fails_its_checks_closes_the_window_in_w2w_with_no_attempt` | verbatim | `a_continuation_that_fails_its_checks_closes_the_window_in_w2w_with_no_attempt` (trace_tests) |  |
| 109 | `a_counter_k_behind_needs_ceil_k_plus_1_over_calls_windows` | verbatim | `a_counter_k_behind_needs_ceil_k_plus_1_over_calls_windows` (export_tests) |  |
| 110 | `each_window_quiesces_again_and_captures_after_its_own_t0_and_a_continuation_does_not` | verbatim | `each_window_quiesces_again_and_captures_after_its_own_t0_and_a_continuation_does_not` (trace_tests), `each_window_quiesces_again_and_captures_after_its_own_t0` (export_tests), `a_continuation_never_captures_again_and_every_attempts_deadline_is_its_own_windows` (trace_tests) |  |
| 111 | `a_proof_quiesced_before_t0_is_refused_by_the_fake_and_so_is_one_captured_after_at_or_past_the_deadline` | mapped | `the_proof_of_an_empty_rescue_must_sit_inside_the_window` (channel_tests) |  |
| 112 | `a_bundle_past_the_deadline_is_not_refused_by_the_door_and_the_reaper_checks_the_whole_chain_itself` | verbatim | `a_bundle_past_the_deadline_is_not_refused_by_the_door_and_the_reaper_checks_the_whole_chain_itself` (trace_tests), `a_bundle_past_the_deadline_is_not_refused_by_the_door` (channel_tests) |  |
| 113 | `a_staged_bundle_is_presented_again_only_when_the_whole_evidence_digest_matches` | verbatim | `a_staged_bundle_is_presented_again_only_when_the_whole_evidence_digest_matches` (export_tests) |  |
| 114 | `the_rescue_and_the_evidence_cover_every_local_ref_and_the_stash` | verbatim | `the_rescue_and_the_evidence_cover_every_local_ref_and_the_stash` (trace_tests) | L2 |
| 115 | `a_failed_requiesce_calls_nothing_and_closes_the_attempt_not_called` | verbatim | `a_failed_requiesce_calls_nothing_and_closes_the_attempt_not_called` (trace_tests) |  |
| 116 | `a_window_with_too_little_left_calls_nothing` | verbatim | `a_window_with_too_little_left_calls_nothing` (export_tests) |  |
| 117 | `a_hung_requiesce_capture_or_call_is_abandoned_at_its_limit_the_child_is_killed_and_the_lock_released` | verbatim | `a_hung_requiesce_capture_or_call_is_abandoned_at_its_limit_the_child_is_killed_and_the_lock_released` (trace_tests) | L1 |
| 118 | `a_hung_delete_or_verify_is_abandoned_at_its_budget_and_retried` | verbatim | `a_hung_delete_or_verify_is_abandoned_at_its_budget_and_retried` (trace_tests) | L1 |
| 119 | `the_wall_clock_stepping_back_cannot_stretch_the_lock_hold` | verbatim | `the_wall_clock_stepping_back_cannot_stretch_the_lock_hold` (trace_tests), `the_wall_clock_stepping_back_cannot_stretch_the_window` (export_tests), `a_hung_delete_or_verify_is_abandoned_at_its_budget_and_retried` (trace_tests), `the_limit_the_call_is_made_under_is_what_is_left_on_the_monotonic_clock` (trace_tests) | L1 |
| 120 | `the_operation_id_fits_the_owners_bound_and_the_prefix_matches_only_its_incarnation` | verbatim | `the_operation_id_fits_the_owners_bound_and_the_prefix_matches_only_its_incarnation` (export_tests) |  |
| 121 | `at_exactly_300_seconds_is_accepted_and_beyond_it_closes_the_attempt_not_called_with_the_id_unspent_and_absent_from_the_listing` | mapped | `at_exactly_300_seconds_is_accepted_and_beyond_it_is_refused_with_the_id_unspent_and_absent_from_the_listing` (channel_tests), `a_clock_bound_refusal_closes_the_attempt_not_called_with_the_id_unspent_and_feeds_the_refusal_counter` (export_tests) |  |
| 122 | `the_clock_check_precedes_the_spent_id_check` | verbatim | `the_clock_check_precedes_the_spent_id_check` (channel_tests) |  |
| 123 | `a_stall_parked_between_reading_at_and_the_cli_run_meets_the_bound_without_a_step` | verbatim | `a_stall_parked_between_reading_at_and_the_cli_run_meets_the_bound_without_a_step` (trace_tests) |  |
| 124 | `the_receipt_check_uses_the_current_answer_alone` | verbatim | `the_receipt_check_uses_the_current_answer_alone` (export_tests) |  |
| 125 | `a_clean_lane_exports_with_an_empty_rescue_and_needs_no_receipt_for_it` | mapped | `a_dirty_lane_exports_a_bundle_and_a_clean_lane_an_empty_record` (export_tests), `an_accepted_empty_rescue_counts_in_the_listing_without_a_bundle` (channel_tests) |  |
| 126 | `a_destination_on_the_node_is_a_partial_and_never_authorizes_delete` | verbatim | `a_destination_on_the_node_is_a_partial_and_never_authorizes_delete` (export_tests) |  |
| 127 | `a_declared_name_is_the_channels_output_id_and_remaining_keeps_the_code_beside_it` | mapped | `the_door_collects_the_declared_outputs_and_the_request_carries_none` (channel_tests), `a_missing_declared_output_is_a_partial_that_never_deletes_and_keeps_retrying` (export_tests), `a_missing_name_or_a_differing_hash_is_a_partial_with_its_detail` (trace_tests) |  |
| 128 | `the_store_is_seeded_at_write_contract_and_a_declaration_mismatch_fails_it` | verbatim | `the_store_is_seeded_at_write_contract_and_a_declaration_mismatch_fails_it` (adapter_tests) |  |
| 129 | `an_mb_error_without_a_receipt_maps_as_the_taxonomy_says` | verbatim | `an_mb_error_without_a_receipt_maps_as_the_taxonomy_says` (trace_tests) | L2 |
| 130 | `w0_never_rewrites_a_durable_spent_answer_and_closes_the_window_spent` | verbatim | `w0_never_rewrites_a_durable_spent_answer_and_closes_the_window_spent` (trace_tests) |  |
| 131 | `a_crash_between_a_spent_w2_and_its_continuation_leaves_a_window_w0_closes` | verbatim | `a_crash_between_a_spent_w2_and_its_continuation_leaves_a_window_w0_closes` (trace_tests) |  |
| 132 | `window_calls_starts_at_zero_and_counts_each_w1b` | verbatim | `window_calls_starts_at_zero_and_counts_each_w1b` (trace_tests) |  |
| 133 | `a_request_level_refusal_is_a_refused_entry_with_no_output_id` | mapped | `an_export_with_neither_a_bundle_nor_a_proof_is_refused_rescue_missing_and_a_missing_root_is_named` (channel_tests) |  |
| 134 | `covers_is_set_only_by_w0_and_w2_and_a_crash_between_w2_and_the_harvest_leaves_acked_below_covers` | verbatim | `covers_is_set_only_by_w0_and_w2_and_a_crash_between_w2_and_the_harvest_leaves_acked_below_covers` (trace_tests) |  |
| 135 | `reconciliation_falls_back_to_the_newest_readable_copy_and_records_the_newer_unreadable_one` | verbatim | `reconciliation_falls_back_to_the_newest_readable_copy_and_records_the_newer_unreadable_one` (reconcile_tests) |  |
| 136 | `harvest_budget_is_in_the_margin_and_the_worked_example_ends_at_h` | mapped | `timeline_matches_the_worked_example` (lease), `the_harvest_is_bounded_by_its_own_budget` (harvest_tests), `worst_case_lateness_step_and_full_budgets_end_by_the_horizon` (tests) |  |
| 137 | `the_evidence_excludes_the_rescue_path_and_marks_an_absent_output` | verbatim | `the_evidence_excludes_the_rescue_path_and_marks_an_absent_output` (export_tests) |  |
| 138 | `only_a_manifold_destination_is_off_the_node_and_a_tree_destination_counts_as_local` | mapped | `the_destination_is_decided_by_kind_and_the_cold_home` (channel_tests), `a_destination_on_the_node_is_a_partial_and_never_authorizes_delete` (export_tests), `the_check_reads_the_destination_scheme_and_never_the_cold_storage_sentence` (trace_tests) |  |
| 139 | `the_store_tag_is_read_by_exact_match_and_an_unknown_or_missing_store_fails_closed` | verbatim | `the_store_tag_is_read_by_exact_match_and_an_unknown_or_missing_store_fails_closed` (channel_tests) |  |
| 140 | `reconciliation_never_counts_an_on_node_entry_as_held_and_lists_it_lost_with_node` | verbatim | `reconciliation_never_counts_an_on_node_entry_as_held_and_lists_it_lost_with_node` (reconcile_tests) |  |
| 141 | `a_clean_lane_with_a_local_only_output_is_a_partial_and_never_deletes` | verbatim | `a_clean_lane_with_a_local_only_output_is_a_partial_and_never_deletes` (trace_tests), `a_destination_on_the_node_is_a_partial_and_never_authorizes_delete` (export_tests) |  |
| 142 | `a_partial_answers_on_node_entry_is_never_added_to_receipts` | verbatim | `a_partial_answers_on_node_entry_is_never_added_to_receipts` (trace_tests) |  |
| 143 | `the_capability_is_derived_from_the_configuration_not_from_a_bucket_being_named` | verbatim | `the_capability_is_derived_from_the_configuration_not_from_a_bucket_being_named` (adapter_tests) |  |
| 144 | `the_journal_address_is_pinned_at_establish_and_a_changed_policy_does_not_redirect_the_read` | verbatim | `the_journal_address_is_pinned_at_establish_and_a_changed_policy_does_not_redirect_the_read` (adapter_tests) |  |
| 145 | `the_journal_key_includes_the_incarnation_and_the_harvest_credential_is_separate_create_only_prefix_scoped_and_can_neither_read_list_nor_delete` | mapped | `the_harvest_writes_a_locked_snapshot_under_the_pinned_prefix_after_the_window` (harvest_tests), `the_harvest_credential_is_create_only_and_scoped_to_its_own_incarnation_prefix` (harvest_tests), `the_harvest_credential_is_scoped_to_its_destination_as_well_as_its_prefix` (harvest_tests), `the_two_credentials_are_separate_files_delivered_at_write_contract_and_outside_the_hash_chain` (adapter_tests), `the_harvest_credential_can_neither_read_list_nor_delete` (harvest_tests) |  |
| 146 | `preflight_takes_the_channel_configuration_as_an_input` | verbatim | `preflight_takes_the_channel_configuration_as_an_input` (adapter_tests) |  |
| 147 | `reconciliation_applies_to_every_row_that_may_have_armed_a_reaper_and_a_copy_proves_teardown_began` | verbatim | `reconciliation_applies_to_every_row_that_may_have_armed_a_reaper_and_a_copy_proves_teardown_began` (trace_tests), `a_row_that_may_have_armed_is_read_even_without_a_copy` (reconcile_tests), `the_ask_precedence_for_an_unread_reading` (reconcile_tests), `an_unread_ask_keys_on_the_nodes_own_flags_through_the_census` (reconcile_tests) |  |
| 148 | `the_incarnation_root_contains_the_checkout_and_the_outputs_allocation_and_a_link_out_is_refused` | verbatim | `the_incarnation_root_contains_the_checkout_and_the_outputs_allocation_and_a_link_out_is_refused` (trace_tests) |  |
| 149 | `the_harvest_put_is_create_if_absent_and_already_exists_counts_as_acknowledged` | verbatim | `the_harvest_put_is_create_if_absent_and_already_exists_counts_as_acknowledged` (harvest_tests) |  |
| 150 | `a_lost_acknowledgement_converges_even_after_torn_down` | verbatim | `a_lost_acknowledgement_converges_even_after_torn_down` (harvest_tests) |  |
| 151 | `the_actor_is_fixed_and_a_changed_generation_digest_would_be_the_general_error` | mapped | `the_seed_declares_the_actors_registry_and_lane_and_the_digest_travels_with_every_call` (adapter_tests), `the_spent_fingerprint_ignores_t0_at_and_deadline_and_covers_commit_owner_expiry_rescue_slot_root_declarations_assignment_actor_and_claim_generation` (channel_tests), `an_expired_credential_and_an_unauthorized_actor_are_errors_and_frame_nothing` (channel_tests) |  |
| 152 | `the_export_call_carries_the_declared_actor_and_never_an_expected_claim_generation` | mapped | `the_seed_declares_the_actors_registry_and_lane_and_the_digest_travels_with_every_call` (adapter_tests), `the_export_call_never_carries_an_expected_claim_generation` (adapter_tests) |  |
| 153 | `the_seed_declares_the_actors_registry_and_lane_and_the_digest_travels_with_every_call` | verbatim | `the_seed_declares_the_actors_registry_and_lane_and_the_digest_travels_with_every_call` (adapter_tests) |  |
| 154 | `the_contract_allocation_is_disjoint_from_every_lane_root_so_no_lane_write_or_delete_reaches_the_credentials` | verbatim | `the_contract_allocation_is_disjoint_from_every_lane_root_so_no_lane_write_or_delete_reaches_the_credentials` (geometry) |  |
| 155 | `declaration_geometry_is_judged_in_one_basis_from_incarnation_root` | verbatim | `declaration_geometry_is_judged_in_one_basis_from_incarnation_root` (geometry) |  |
| 156 | `an_escaped_writer_holding_an_outputs_file_blocks_the_export` | mapped | `escaped_writer_in_a_window_closes_the_attempt_not_called_and_names_the_pids` (export_tests), `escaped_writer_blocks_export_and_is_named` (tests) |  |
| 157 | `the_lane_handle_writes_its_declared_outputs_and_handoff_under_the_outputs_root_and_nowhere_outside_the_lane_roots` | verbatim | `the_lane_handle_writes_its_declared_outputs_and_handoff_under_the_outputs_root_and_nowhere_outside_the_lane_roots` (trace_tests), `the_lane_handle_follows_no_link_planted_inside_a_lane_root` (trace_tests) |  |
| 158 | `a_failed_arming_started_write_refuses_row_write_failed_and_never_calls_the_verb` | verbatim | `a_failed_arming_started_write_refuses_row_write_failed_and_never_calls_the_verb` (adapter_tests) |  |
| 159 | `the_first_copy_for_a_covers_is_the_copy_of_record_and_a_transient_read_failure_only_under_reports` | verbatim | `the_first_copy_for_a_covers_is_the_copy_of_record_and_a_transient_read_failure_only_under_reports` (harvest_tests), `a_later_covers_supersedes_an_under_reporting_copy` (harvest_tests) |  |
| 160 | `the_receipts_reason_detail_is_the_entrys_own_detail` | verbatim | `the_receipts_reason_detail_is_the_entrys_own_detail` (trace_tests) |  |
| 161 | `newer_unreadable_is_null_when_no_copy_exists` | verbatim | `newer_unreadable_is_null_when_no_copy_exists` (reconcile_tests) |  |
| 162 | `the_two_credentials_are_separate_files_delivered_at_write_contract_and_outside_the_hash_chain` | verbatim | `the_two_credentials_are_separate_files_delivered_at_write_contract_and_outside_the_hash_chain` (adapter_tests) |  |
| 163 | `an_expired_harvest_credential_fails_the_harvest_with_credential_expired_and_retries` | verbatim | `an_expired_harvest_credential_fails_the_harvest_with_credential_expired_and_retries` (harvest_tests) |  |
| 164 | `store_init_refusal_fails_write_contract` | verbatim | `store_init_refusal_fails_write_contract` (adapter_tests) |  |
| 165 | `a_local_cold_home_is_refused_at_preflight_and_either_the_capability_or_the_configuration_failing_refuses` | verbatim | `a_local_cold_home_is_refused_at_preflight_and_either_the_capability_or_the_configuration_failing_refuses` (adapter_tests) |  |
| 166 | `journal_prefix_overlap_is_compared_by_path_segment_and_is_not_judged_for_a_local_home` | mapped | `the_journal_prefix_is_validated_and_disjoint_from_the_object_prefix` (adapter_tests), `journal_prefix_overlap_is_not_judged_for_a_local_home` (adapter_tests) |  |
| 167 | `declared_paths_obey_the_channels_lexical_rule` | mapped | `declaration_geometry_is_judged_in_one_basis_from_incarnation_root` (geometry), `declaration_invalid_refuses_through_the_adapter_before_any_verb` (adapter_tests) |  |
| 168 | `the_unknown_assignment_text_is_pinned_as_a_template_matched_with_the_assignment_id` | verbatim | `the_unknown_assignment_text_is_pinned_as_a_template_matched_with_the_assignment_id` (channel_tests) |  |
| 169 | `an_exported_entry_with_a_wrong_hash_and_a_local_destination_gets_the_destination_code` | verbatim | `an_exported_entry_with_a_wrong_hash_and_a_local_destination_gets_the_destination_code` (trace_tests) |  |
| 170 | `no_copy_asks_only_where_teardown_was_known_or_due` | mapped | `the_ask_precedence_for_an_unread_reading` (reconcile_tests), `an_unread_ask_keys_on_the_nodes_own_flags_through_the_census` (reconcile_tests) |  |
| 171 | `a_row_with_arming_started_false_is_not_applicable_with_every_field_set_and_a_row_that_may_have_armed_is_read` | mapped | `a_row_with_arming_started_false_is_not_applicable_with_every_field_set` (reconcile_tests), `a_row_that_may_have_armed_is_read_even_without_a_copy` (reconcile_tests) |  |
| 172 | `arming_started_is_written_before_the_start_reaper_verb` | verbatim | `arming_started_is_written_before_the_start_reaper_verb` (adapter_tests) |  |
| 173 | `the_ask_precedence_for_an_unread_reading` | verbatim | `the_ask_precedence_for_an_unread_reading` (reconcile_tests) |  |
| 174 | `the_unread_bundle_rule_for_missing_and_unjudged` | mapped | `unread_lists_every_output_once_the_bundle_included_a_remaining_entry_wins_and_a_settled_rescue_is_omitted` (reconcile_tests), `an_unread_output_is_listed_once` (reconcile_tests) |  |
| 175 | `unread_lists_every_output_once_the_bundle_included_a_remaining_entry_wins_and_a_settled_rescue_is_omitted` | verbatim | `unread_lists_every_output_once_the_bundle_included_a_remaining_entry_wins_and_a_settled_rescue_is_omitted` (reconcile_tests) |  |
| 176 | `a_spent_window_feeds_the_spent_counter_and_resets_the_refusal_counter` | verbatim | `a_spent_window_feeds_the_spent_counter_and_resets_the_refusal_counter` (export_tests) |  |
| 177 | `the_journal_prefix_is_validated_and_disjoint_from_the_object_prefix` | verbatim | `the_journal_prefix_is_validated_and_disjoint_from_the_object_prefix` (adapter_tests) |  |
| 178 | `the_stub_handoff_is_written_after_the_freeze_and_before_the_evidence_digest_under_the_outputs_allocation_and_never_dirties_the_checkout` | verbatim | `the_stub_handoff_is_written_after_the_freeze_and_before_the_evidence_digest_under_the_outputs_allocation_and_never_dirties_the_checkout` (trace_tests) |  |
| 179 | `a_failed_stub_write_closes_the_attempt_not_called` | verbatim | `a_failed_stub_write_closes_the_attempt_not_called` (export_tests) |  |
| 180 | `the_handoff_is_a_declared_large_evidence_output` | mapped | `declared_outputs_are_validated_by_kind_id_path_and_handoff` (geometry), `declaration_invalid_refuses_through_the_adapter_before_any_verb` (adapter_tests) |  |
| 181 | `a_clean_lane_that_wrote_its_own_handoff_still_proves_an_empty_rescue` | verbatim | `a_clean_lane_that_wrote_its_own_handoff_still_proves_an_empty_rescue` (export_tests) |  |
| 182 | `declaration_invalid_refuses_duplicate_ids_or_paths_a_missing_or_second_bundle_a_forbidden_kind_a_path_outside_the_outputs_allocation_and_a_handoff_that_is_not_large_evidence` | mapped | `declaration_invalid_refuses_through_the_adapter_before_any_verb` (adapter_tests), `declared_outputs_are_validated_by_kind_id_path_and_handoff` (geometry) |  |
| 183 | `the_check_reads_the_destination_scheme_and_never_the_cold_storage_sentence` | verbatim | `the_check_reads_the_destination_scheme_and_never_the_cold_storage_sentence` (trace_tests) |  |
| 184 | `a_remote_declaration_refuses_a_coordination_text_output` | mapped | `declaration_invalid_refuses_through_the_adapter_before_any_verb` (adapter_tests), `declared_outputs_are_validated_by_kind_id_path_and_handoff` (geometry) |  |
| 185 | `the_journal_prefix_comes_from_configuration_at_establish_and_the_read_uses_the_recorded_pair` | mapped | `a_configured_journal_prefix_is_what_establish_pins_and_the_harvest_writes_under` (harvest_tests), `the_journal_address_is_pinned_at_establish_and_a_changed_policy_does_not_redirect_the_read` (adapter_tests), `the_read_uses_the_recorded_destination_and_prefix_not_the_current_configuration` (reconcile_tests) |  |
| 186 | `a_missing_name_or_a_differing_hash_is_a_partial_with_its_detail` | verbatim | `a_missing_name_or_a_differing_hash_is_a_partial_with_its_detail` (trace_tests) |  |
| 187 | `answer_kinds_set_export_state_rescue_and_undeclared_as_the_table_says` | verbatim | `answer_kinds_set_export_state_rescue_and_undeclared_as_the_table_says` (trace_tests), `a_rescue_already_present_is_left_alone_by_a_later_partial_or_refused_answer` (trace_tests), `a_spent_in_doubt_or_not_called_answer_leaves_a_prior_partial_row_alone` (trace_tests) |  |
| 188 | `receipts_only_grow_and_delete_never_rests_on_them` | verbatim | `receipts_only_grow_and_delete_never_rests_on_them` (trace_tests) |  |
| 189 | `window_close_updates_the_ask_counters_once_per_window_and_resets_as_stated` | verbatim | `window_close_updates_the_ask_counters_once_per_window_and_resets_as_stated` (trace_tests), `a_window_of_several_calls_updates_the_ask_counters_once_through_real_ticks` (trace_tests) |  |
| 190 | `the_refusal_counter_changes_reason_and_clock_bound_feeds_it` | verbatim | `the_refusal_counter_changes_reason_and_clock_bound_feeds_it` (trace_tests) |  |
| 191 | `a_swept_or_refused_incarnation_opens_no_window_and_is_never_stranded` | verbatim | `a_swept_or_refused_incarnation_opens_no_window_and_is_never_stranded` (export_tests) |  |
| 192 | `a_fire_between_stranded_windows_still_writes_the_row_and_sets_stranded_at_h` | verbatim | `a_fire_between_stranded_windows_still_writes_the_row_and_sets_stranded_at_h` (trace_tests) |  |
| 193 | `a_call_that_crosses_h_follows_the_answer_table` | verbatim | `a_call_that_crosses_h_follows_the_answer_table` (trace_tests) |  |
| 194 | `stranded_retries_follow_the_cadence_measured_from_the_persisted_window_start` | verbatim | `stranded_retries_follow_the_cadence_measured_from_the_persisted_window_start` (export_tests) |  |
| 195 | `partial_export_keeps_retrying_through_the_horizon_and_beyond_at_the_stranded_cadence` | mapped | `a_missing_declared_output_is_a_partial_that_never_deletes_and_keeps_retrying` (export_tests), `partial_answers_after_stranding_leave_the_label_alone_and_only_exported_replaces_it` (export_tests), `stranded_retries_follow_the_cadence_measured_from_the_persisted_window_start` (export_tests) |  |
| 196 | `attempt_detail_is_bounded_to_the_policy_number_and_older_ids_derive_from_n` | verbatim | `attempt_detail_is_bounded_to_the_policy_number_and_older_ids_derive_from_n` (export_tests) |  |
| 197 | `policy_validation_refuses_min_export_window_not_below_the_export_budget_counts_under_one_stranded_retry_below_poll_and_a_zero_harvest_budget_or_grace` | mapped | `policy_validation_refuses_the_numbers_that_cannot_hold_together` (adapter_tests) |  |
| 198 | `declared_outputs_are_validated_and_an_absent_output_is_refused_output_missing` | mapped | `declared_outputs_are_validated_by_kind_id_path_and_handoff` (geometry), `a_missing_declared_output_is_a_partial_that_never_deletes_and_keeps_retrying` (export_tests) |  |
| 199 | `the_harvest_runs_after_the_window_and_after_delete_and_verify_and_before_step_6` | verbatim | `the_harvest_runs_after_the_window_and_after_delete_and_verify_and_before_step_6` (trace_tests) |  |
| 200 | `a_failed_harvest_is_retried_every_fire_including_after_torn_down_and_never_gates_delete` | verbatim | `a_failed_harvest_is_retried_every_fire_including_after_torn_down_and_never_gates_delete` (harvest_tests) |  |
| 201 | `a_harvest_covers_a_node_revision_and_an_older_copy_never_wins_even_after_a_clock_step_back` | mapped | `the_harvest_writes_a_locked_snapshot_under_the_pinned_prefix_after_the_window` (harvest_tests), `copies_are_ordered_by_node_revision_never_by_a_clock` (reconcile_tests) |  |
| 202 | `an_unknown_assignment_after_seeding_reads_as_node_error_and_differs_from_an_empty_listing_and_an_unreadable_copy` | mapped | `an_unknown_assignment_after_seeding_is_harvested_as_a_node_error` (harvest_tests), `an_unreadable_listing_with_a_node_error_reads_as_node_error` (reconcile_tests), `an_empty_listing_is_nothing_with_the_declared_outputs_missing_as_never_framed` (reconcile_tests) |  |
| 203 | `the_harvest_is_bounded_by_its_own_budget` | verbatim | `the_harvest_is_bounded_by_its_own_budget` (harvest_tests) |  |
| 204 | `reconciliation_reads_the_newest_harvest_at_gone_and_once_after_the_grace_and_is_then_final` | mapped | `the_reading_is_final_only_after_the_grace_and_is_then_kept` (reconcile_tests), `the_second_read_settles_on_the_newer_copy_and_carries_only_its_own_ask` (reconcile_tests), `a_later_covers_supersedes_an_under_reporting_copy` (harvest_tests) |  |
| 205 | `all_is_one_operation_reading_exported_and_nothing_is_stitched_across_operations` | verbatim | `all_is_one_operation_reading_exported_and_nothing_is_stitched_across_operations` (reconcile_tests) |  |
| 206 | `an_accepted_empty_rescue_counts_as_held` | verbatim | `an_accepted_empty_rescue_counts_as_held` (reconcile_tests) |  |
| 207 | `best_operation_ties_go_to_the_later_in_journal_order` | verbatim | `best_operation_ties_go_to_the_later_in_journal_order` (reconcile_tests) |  |
| 208 | `an_empty_listing_is_nothing_with_the_declared_outputs_missing_as_never_framed` | verbatim | `an_empty_listing_is_nothing_with_the_declared_outputs_missing_as_never_framed` (reconcile_tests) |  |
| 209 | `identical_bytes_under_two_names_both_appear_in_objects` | verbatim | `identical_bytes_under_two_names_both_appear_in_objects` (reconcile_tests) |  |
| 210 | `unread_keeps_the_nodes_last_report_labelled_node_reported_and_asks_once` | mapped | `unread_lists_every_output_once_the_bundle_included_a_remaining_entry_wins_and_a_settled_rescue_is_omitted` (reconcile_tests), `the_ask_precedence_for_an_unread_reading` (reconcile_tests) |  |
| 211 | `a_backend_without_a_listing_an_off_node_destination_or_a_journal_harvest_is_refused_at_preflight` | mapped | `every_check_is_load_bearing` (tests), `preflight_refuses_a_channel_without_the_listing` (trace_tests), `preflight_refuses_a_destination_on_the_node` (trace_tests), `preflight_refuses_without_a_journal_harvest` (trace_tests) |  |
| 212 | `rescue_object_is_required_or_proven_empty` | mapped | `an_export_with_neither_a_bundle_nor_a_proof_is_refused_rescue_missing_and_a_missing_root_is_named` (channel_tests), `a_dirty_lane_exports_a_bundle_and_a_clean_lane_an_empty_record` (export_tests), `the_proof_of_an_empty_rescue_must_sit_inside_the_window` (channel_tests), `an_accepted_empty_rescue_counts_as_held` (reconcile_tests) |  |
| 213 | `rescue_touches_no_branch` | verbatim | `rescue_touches_no_branch` (export_tests) |  |
| 214 | `undeclared_bytes_stay_behind_and_the_receipt_says_so` | verbatim | `undeclared_bytes_stay_behind_and_the_receipt_says_so` (trace_tests) |  |
| 215 | `stranded_outputs_are_not_deleted` | mapped | `stranded_outputs_are_not_deleted_and_the_label_changes_once_at_the_horizon` (export_tests) |  |
| 216 | `stop_outcomes_are_typed_and_never_claim_release` | verbatim | `stop_outcomes_are_typed_and_never_claim_release` (tests) |  |
| 217 | `delete_unverified_names_the_holder` | verbatim | `delete_unverified_names_the_holder` (tests) |  |
| 218 | `confirm_gone_needs_positive_evidence_at_any_time` | verbatim | `confirm_gone_needs_positive_evidence_at_any_time` (tests) |  |
| 219 | `observation_error_is_unknown` | verbatim | `observation_error_is_unknown` (tests) |  |
| 220 | `platform_held_node_unreachable_has_two_answers` | verbatim | `platform_held_node_unreachable_has_two_answers` (census), `platform_held_node_unreachable_has_two_answers` (tests) |  |
| 221 | `doubt_becomes_one_ask` | verbatim | `doubt_becomes_one_ask` (tests) |  |
| 222 | `gone_is_a_tombstone` | verbatim | `gone_is_a_tombstone` (tests) |  |
| 223 | `gone_is_a_tombstone_and_a_loss_report_is_never_pruned` | verbatim | `gone_is_a_tombstone_and_a_loss_report_is_never_pruned` (census) |  |
| 224 | `reflinked_fake_charges_the_larger_figure` | verbatim | `reflinked_fake_charges_the_larger_figure` (census) |  |
| 225 | `released_allocation_counts_zero_and_contract_counts_until_the_row_is_gone` | verbatim | `released_allocation_counts_zero_and_contract_counts_until_the_row_is_gone` (census) |  |
| 226 | `contract_counts_until_the_row_is_gone` | verbatim | `contract_counts_until_the_row_is_gone` (tests) |  |
| 227 | `a_gap_never_reads_as_zero` | verbatim | `a_gap_never_reads_as_zero` (census) |  |
| 228 | `intent_row_counts_face_before_any_pool_exists` | verbatim | `intent_row_counts_face_before_any_pool_exists` (census) |  |
| 229 | `stale_reading_is_a_gap` | verbatim | `stale_reading_is_a_gap` (census) |  |
| 230 | `axes_coexist` | verbatim | `axes_coexist` (census) |  |
| 231 | `two_occupancies_are_separate` | verbatim | `two_occupancies_are_separate` (census) |  |
| 232 | `unattributed_tree_gets_its_own_row_keyed_without_boot` | verbatim | `unattributed_tree_gets_its_own_row_keyed_without_boot` (tests) |  |
| 233 | `stale_node_revision_is_refused` | verbatim | `stale_node_revision_is_refused` (census) |  |
| 234 | `census_row_loads_fail_closed` | verbatim | `census_row_loads_fail_closed` (census) |  |
| 235 | `incarnation_isolation` | verbatim | `incarnation_isolation` (tests) |  |
| 236 | `reaper_refuses_foreign_incarnation` | verbatim | `reaper_refuses_foreign_incarnation` (tests) |  |
