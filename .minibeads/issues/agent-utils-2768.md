---
title: 'agentctl-chat-owner-loop-headless-test-load-sensitive: the chat owner-loop headless test fails under full parallel load'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- chat
- tests
- flake-triage
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T12:50:00-05:00
---

# Description

`chat_service::tests::the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` in `rs/agentctl` fails under full parallel load with `chat delivery was cancelled before queue drain`, and passes alone, 3 of 3 and more. Seen on 2026-12-03 in two lanes' full runs.

# Design

- First a pre-fix check: does the red come from those lanes' own changes, or from main?
- Reproduce under a CPU quota in a scratch scope.
- Replace any wall-clock wait in the test with a condition wait under the hang backstop (owner rule 346), with the assertion unchanged.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- A red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Staffed with cl-flaketriage, after #2655. Related: owner rule 346.

## Evidence and fix (2026-12-04, cl-flaketriage)

Pre-fix check, from main's code: `chat_service.rs` is unchanged on main since cl-launchargs' base 2435af30e. That branch has no diff under `chat_service.rs`, `chat_runtime*` or `headless/`. mu-tokenredact hit the same red on its own branch, and both lanes saw the test pass alone.

Mechanism: both red logs (one full library run each, 2026-12-03) panic at the post-loop assert with `chat delivery was cancelled before queue drain`. Neither log has an `owner-loop test harness:` line, so no hang guard tripped. `done` had seen the request settled: pending, with "the headless wrapper is not running". The harness then sleeps 300 ms and stops the loop. A delivery pass that ran into that stop failed its drain because the runtime was cancelled. `deliver_request_with` recorded that refusal as the request's delivery error, replacing the real reason. A real bridge restart leaves the same misleading error on a pending request. #2563 describes the same test failing a different way: a hang guard stopping a slow loop.

The fix: `CoordinatorDelivery::cancelled()` says whether the loop running a delivery is stopping. It defaults to false. The service delivery answers from its stop state, and the wrappers forward it. `deliver_request_with` notes the request's phase and delivery error when its pass starts. When the pass fails while the loop is stopping, it puts the two fields back through `BridgeState::restore_delivery_state` and answers Pending with the kept error. That can happen at the first message-state read, at the drain or submit, or at the message-state read after it. `restore_delivery_state` writes only those two fields under the state lock, so a blocked span is not extended to the stop. The same refusal while the loop runs on is still recorded.

Runs, in one step: a debug test build, each test in its own user scope, host load1 143 to 166.
- Red on the test-only commit: the new test `a_pass_cut_short_by_the_loops_stop_keeps_the_requests_recorded_error` fails with `Pending("chat delivery was cancelled before queue drain")`.
- Before the fix, `the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` ran x3 under CPUQuota=25%: 3/3 passed (0.45 to 0.71 s). The quota alone does not reproduce its red, which needs the full parallel suite. So the discriminating red is the new test, which stops the loop mid-pass instead of relying on timing.
- Green with the fix:
  - The new test passes.
  - `chat_runtime::tests`: 433/433.
  - The owner-loop test x3 under CPUQuota=25%: 3/3 (0.54 to 0.63 s).
- `chat_service::`: 292 of 294 passed. The 2 reds are known load flakes, both stopped by the owner-loop harness's wall guard after the loop missed `done`: `a_headless_reply_block_is_captured_by_the_owner_loop_from_its_event_log` (#2563) and `a_reminder_the_queue_does_not_type_waits_until_the_coordinator_is_busy_and_idle_again` (#803). The new paths run only once the loop is stopping, and in both reds that stop came from the guard itself.
- `cargo fmt --check` found one layout diff, fixed with rustfmt's own lines. Release clippy with warnings denied is clean.

No assertion is weakened. The owner-loop test is unchanged. The new test asserts that a pass the stop cuts short keeps the request's phase, error and blocked span, and that the same refusal is still recorded while the loop runs. Not shown: a red of the owner-loop test itself under a CPU quota. It passed 3/3 at 25% both before and after the fix.
