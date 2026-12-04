---
title: 'agentctl-chat-owner-loop-headless-test-load-sensitive: the chat owner-loop headless test fails under full parallel load'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- chat
- tests
- flake-triage
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T16:29:00-05:00
closed_at: 2026-12-04T16:29:00-05:00
---

# Description

`chat_service::tests::the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` in `rs/agentctl` fails under full parallel load with `chat delivery was cancelled before queue drain`, and passes alone, 3 of 3 and more. Seen on 2026-12-03 in two lanes' full runs.

# Design

- First a pre-fix check: does the red come from those lanes' own changes, or from main?
- Reproduce under a CPU quota in a scratch scope. Done, but the quota alone did not reproduce the red; see the amended criterion below.
- Replace any wall-clock wait in the test with a condition wait under the hang backstop (owner rule 346), with the assertion unchanged. Amended 2026-12-04: the test itself has no wall-clock wait. The owner-loop harness's 300 ms grace between `done` and the stop is kept. After the fix it decides no verdict: wherever the stop falls in a pass, the request keeps its recorded error. The grace is in `owner_loop_timed`, which every owner-loop test shares, so any change to it belongs with #2563, which owns that harness's guards.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- ~~A red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.~~ Amended 2026-12-04, liaison 1768: the CPU-quota red of the owner-loop test was NOT reproduced. `the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` passed 3/3 at CPUQuota=25% both before and after the fix. Instead, a deterministic red/green on the path the original red implies. `a_pass_cut_short_by_the_loops_stop_keeps_the_requests_recorded_error` stops the loop in the middle of a pass whose drain the stop refuses. It is red on the code before the fix and green with it. The Notes map the original red's log line to that path and record the runs and load1.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Staffed with cl-flaketriage, after #2655. Related: owner rule 346.

## Evidence and fix (2026-12-04, cl-flaketriage)

Pre-fix check, from main's code: `chat_service.rs` is unchanged on main since cl-launchargs' base 2435af30e. That branch has no diff under `chat_service.rs`, `chat_runtime*` or `headless/`. mu-tokenredact hit the same red on its own branch, and both lanes saw the test pass alone.

Mechanism: both red logs (one full library run each, 2026-12-03) panic at the post-loop assert with `chat delivery was cancelled before queue drain`. Neither log has an `owner-loop test harness:` line, so no hang guard tripped. `done` had seen the request settled: pending, with "the headless wrapper is not running". The harness then sleeps 300 ms and stops the loop. A delivery pass that ran into that stop failed its drain because the runtime was cancelled. `deliver_request_with` recorded that refusal as the request's delivery error, replacing the real reason. A real bridge restart leaves the same misleading error on a pending request. #2563 describes the same test failing a different way: a hang guard stopping a slow loop.

The fix: `CoordinatorDelivery::cancelled()` says whether the loop running a delivery is stopping. It defaults to false. The service delivery answers from its stop state, and the wrappers forward it. `deliver_request_with` notes the request's phase and delivery error when its pass starts. When the pass fails while the loop is stopping, it puts the two fields back through `BridgeState::restore_delivery_state` and answers Pending with the kept error. That can happen at the first message-state read, at the drain or submit, or at the message-state read after it. `restore_delivery_state` writes only those two fields under the state lock, so a blocked span is not extended to the stop. The same refusal while the loop runs on is still recorded.

How the new test forces that path: the original red's line is `chat delivery was cancelled before queue drain`, printed by the post-loop assert as the request's error. That error comes from one interleaving. A pass starts on a request already pending with "the headless wrapper is not running". The loop's stop lands before the pass's drain. The drain refuses because the runtime is cancelled, and `deliver_request_with` records the refusal over the reason. `a_pass_cut_short_by_the_loops_stop_keeps_the_requests_recorded_error` builds exactly that state with no timing. The request is pending with that reason. The test double's queue holds the prompt. Its next drain is refused with the same message. Its `cancelled()` answers yes, as the stopped loop's does. The test then asserts the request keeps its phase, error and blocked span. On the code before the fix the pass records the refusal (`Pending("chat delivery was cancelled before queue drain")`, the original red's text). With the fix the request keeps its reason. The same refusal while the loop runs on is still recorded.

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

## Review folds and the A/B of the two chat_service reds (2026-12-04, cl-flaketriage)

The cold review's SHOULDs are folded in. There are tests for the other two put-back sites: the first queue read and the read after the drain. The test double can now refuse the Nth queue read once, and end a drain early with a reason. A new guarded arm keeps a request that is still pending while the loop is stopping as the pass found it. Before, a drain the stop ended early could record "request remains pending: <a reason the stop caused>". Two tests check that the loop's wrappers pass the stop through: the owner loop's `TypingWatch` over `CancellableDelivery`, and repoint's `PreviousQueue` over `CancellableDelivery`.

One step: a debug test build, each test alone in its own user scope, host load1 137 to 155.
- On the fold tip, the six #2768 tests pass and `chat_runtime::tests` passes 436/436.
- Five mutants, each built and run, then restored. Each turned its test red:

| Mutant | Test | Red |
|---|---|---|
| no first-read guard | `a_queue_read_the_stop_refuses_keeps_the_requests_recorded_error` | the read refusal recorded |
| no re-probe guard | `a_recovery_probe_the_stop_refuses_keeps_the_requests_recorded_error` | the read refusal recorded |
| no still-pending guard | `a_drain_the_stop_ends_early_keeps_the_requests_recorded_error` | `request remains pending: <the stop's reason>` recorded |
| `TypingWatch::cancelled` answers false | `the_owner_loops_delivery_chain_says_when_its_stop_is_set` | assertion failed |
| `PreviousQueue::cancelled` answers false | `the_previous_queue_says_when_the_loops_stop_is_set` | assertion failed |

- `cargo fmt --check` found two layout diffs in the new test code, fixed with rustfmt's own lines. Release clippy with warnings denied is clean, and `check_issue_parse` is ok.

A/B of the two `chat_service` tests that were red in the earlier module run. Each ran alone on the fold tip and on main as it then stood, under the same conditions in the same step, plus one `chat_service::` module run per tree.
- A = `a_headless_reply_block_is_captured_by_the_owner_loop_from_its_event_log` (#2563).
- B = `a_reminder_the_queue_does_not_type_waits_until_the_coordinator_is_busy_and_idle_again` (#803).

| Run | Fold tip | Main |
|---|---|---|
| A alone, no quota | 3/3 (1.55 to 1.59 s) | 3/3 (1.55 to 1.56 s) |
| A alone, CPUQuota=25% | 3/3 (1.72 to 1.81 s) | 2/3: one red at the 240 s WALL guard |
| B alone, no quota | 3/3 (4.50 to 4.53 s) | 3/3 (4.51 to 5.80 s) |
| B alone, CPUQuota=25% | 3/3 (5.33 to 5.63 s) | 3/3 (5.28 to 5.55 s) |
| `chat_service::` module | 295 of 296: A red at the 240 s WALL guard | 294/294 (one green, weak evidence) |

Attribution:
- A (#2563): main showed the same red without this change, alone under a 25% quota, with the same signature as the fold tip's module red. The harness printed "the WALL guard (240s) stopped the loop before `done`" with about 0.6 s of loop-thread CPU, the loop thread asleep on a futex, then 0 replies captured against 1. The red predates this change.
- B (#803): no red in 14 runs on either tree in this step (12 alone, 2 in the module runs). Its attribution rests only on the signature of the one red in the earlier module run: the 360 s WALL guard (12 x the test's 30 s limit), the loop thread running with 62 s of CPU, then 0 reminders typed against 1, which is #803's "expected one reminder typed, got 0". It has not been seen red on main.

Is #803's test on this change's path? (a read-only trace; lines in `rs/agentctl/src` as of this change's tip): no.
- The test drives the reply reminders. They wrap `CancellableDelivery` in `TypingWatch` (`chat_service/reply_reminders.rs:782`, `:1099`).
- They call `settle_reminder` and `deliver_reminder`, which use only `screen` through `guard_typing` (`chat_runtime/reply_reminders.rs:587`), `submit_once` (`:591`), `message_state` (`:600`, `:627`, `:643`) and `withdraw` (`:639`). All of these are unchanged.
- `CoordinatorDelivery::cancelled()` is new, so it is called only from lines this change added. Those are the guards in `deliver_request_with` (`chat_runtime.rs:18554`, `:18637`, `:18681`, `:18689`) and the forwarders (`chat_service.rs:4749`, `:4948`, `chat_service/repoint.rs:123`).
- The test's request is delivered once in its setup (`chat_service.rs:25100`, through `:15746`) by a pass that succeeds. That pass runs only the new clone of the phase and error (`chat_runtime.rs:18526`) and returns Delivered at `:18641`-`:18648`, never reaching a guard or the put-back.
- During the loop the request is already delivered. `deliver_request_with` gets no work for it, and would return at `:18538` if it did.

#803 is therefore attributed as is.

## Resolution

[claude-opus-5-5, cl-flaketriage] Closed 2026-12-04. Landed on main as 938cadd9c (nine commits, 2bedef4ab..938cadd9c). `land-main --replay-base 126e5f29f` replayed the gated branch onto main e205949d5. The landed files are byte-identical to the gated tree 87a5d0bec. Gate run 1796417578595657172-9f0edeb5: pass, 54 steps, nothing failed, incomplete or known-red. In it, `rust.agentctl.test` ran 3,398 cases, 3,395 passed and 0 failed.

The fix: a delivery pass that the owner loop's stop cuts short puts its request back as it found it, phase and recorded error, instead of recording the stop's own refusal. That holds at every site where the stop can end a pass. The stop reaches the delivery through every wrapper the loop and repoint build.

The two `chat_service` reds seen during the work are attributed as the Notes record. #2563's was reproduced on main, alone, under a CPU quota, with the same signature. #803's test is not on this change's path, by a read-only trace. Acceptance criterion 2 is amended as recorded above: the owner-loop test's CPU-quota red was not reproduced, and the deterministic red/green on the path the original red implies stands in for it.
