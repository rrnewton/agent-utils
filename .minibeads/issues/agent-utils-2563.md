---
title: 'agentctl-chat-service-owner-loop-load-flakes: two chat_service tests fail under load'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-29T10:03:38-05:00
updated_at: 2026-11-30T21:14:00-05:00
---

# Description

[mu-rustflakes] Owner rule 346: no gating check may depend on wall-clock timing; every gating check must pass on a hot machine with no wall-clock budgets. Two `chat_service` library tests in `rs/agentctl` fail under host load while passing at once in isolation:

- `chat_service::tests::the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` panics with `chat delivery was cancelled before queue drain` (reported at chat_service.rs:17112; the test begins at line 17049). A delivery that a loaded host merely slows is being cancelled before its queue drain completes, and the test takes the cancellation as its verdict.
- `chat_service::tests::a_headless_reply_block_is_captured_by_the_owner_loop_from_its_event_log` fails an equality of 0 against 1 (reported at chat_service.rs:18748; the test begins at line 18684): the owner loop had captured no reply block at the moment the test looked.

Measured evidence, 2026-11-29: one full `chat_service` library run finished 852 passed and 2 failed in 851.95 s with host load1 about 207 (load averages 207/227/241 of 316 hardware threads, below the 237 hot threshold); the same two tests rerun in isolation both passed in 1.58 s. That gap is the signature of a timing assumption — a fixed timeout expiring, a cancellation racing a drain, or an assertion that an asynchronous capture has already happened — not of the behaviours the tests are named for.

Unassigned.

# Design

- Find each test's timing assumption: a sleep, a fixed timeout or cancellation deadline, or an assertion read before the owner loop's asynchronous work (queue drain, event-log capture) has observably completed.
- Wait on the condition itself with a generous hang backstop: the queue reaching its drained state, the captured reply block being present. The backstop only reports a hang; it never decides the verdict.
- If a cancellation deadline is part of the product behaviour under test, drive it with the test's own clock or an explicit signal rather than host wall time, as neighbouring chat_service tests do with bounded runtimes and condition waits.
- If either test cannot be made condition-based promptly, disable only that test with `#[ignore]` naming this issue and the condition-based replacement, and keep this issue open for its return.

# Acceptance Criteria

- Both tests pass repeatedly (5x unloaded and 5x under CPUQuota 25%, and on a hot host at load1 >= 237 where available) with load1 recorded per run in Notes.
- No verdict in either test is decided by a fixed wall-clock timeout, a racing cancellation, or an unsynchronised read of asynchronous capture; remaining durations are hang backstops only.
- The behaviours the tests are named for (owner loop queues a headless coordinator's requests without a terminal backend; a headless reply block is captured from its event log) stay asserted.

# Notes

Filed 2026-11-29 at the lead coordinator's request. Related: #2550 (the same rule applied to the tmux lifecycle and lock-rank tests), #1765.

2026-11-30, cl-flaketriage, during the `#2575 agentctl-lib-tests-parallel-flake` runs: `a_headless_reply_block_is_captured_by_the_owner_loop_from_its_event_log` failed in 3 of 14 parallel library runs on 2026-11-30 (release build of main as the gate's `rust.agentctl.test` step builds it, 316 test threads (the default), TMPDIR in a fresh `/dev/shm` directory as the step sets it, host load1 160 to 230), with the same 0 against 1 at `chat_service.rs:18748`. `the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` did not fail in those runs. In the 7 kept gate logs of the step (4 test threads) both passed every time.

2026-11-30 evening, cl-flaketriage, interim findings. #2563 is deferred behind #2594 and #2628 by coordb, and returns once the diagnostic below has caught a real red.
- Not red in any kept gate journal: every retained `rust.agentctl.test` journal times both tests at 0.5 to 1.5 s, all ok (the gate runs agentctl at 4 test threads).
- Red in heavy parallel runs: `the_owner_loop_queues_a_headless_coordinators_requests_without_herdr` failed in 3 of 10 full library runs at the default 316 threads on 11-30, with TMPDIR on disk (6 to 14 min runs, load1 186 to 317). `a_headless_reply_block_is_captured_by_the_owner_loop_from_its_event_log` failed in 0 of those 10, but 3 of 14 in the morning's runs with TMPDIR in RAM. The `chat_service::` module alone, 3 runs on main at load1 233 to 280, passed both.
- Mechanism (from the code): neither red is a behaviour assertion. The owner-loop test harness (`owner_loop_timed`) stops the loop at its hang guard, 12x the test's limit in wall time or 6x in loop-thread CPU, 180 s of wall for the first test. That happens before the delivery settles ("chat delivery was cancelled before queue drain": the stop cancels the delivery runtime) or before the reply is captured (replies 0 vs 1). Solo the loop needs about 1.5 s, so in those runs it waited about 100 times longer.
- Hypothesis (not shown): lock contention, not CPU. Both tests build on the subagents Fixture, so #2596's shared target-lock root and fake pane `owned` are the candidate. Next: (a) a test-side diagnostic: when the guard trips, name the guard, the loop-thread CPU used, and the loop thread's scheduler state and kernel wait channel; (b) once it has caught a real red, a full-run A/B with the two tests on their own pane (`Fixture::use_pane`).
- Watch item, separate: `chat_service::tests::async_ack_does_not_block_later_intake_or_delivery_and_shutdown_owns_inflight` failed once on main (82416ef7b, module run 3 of 3), at chat_service.rs:10406, "stop must not launch queued ACKs". It gets its own number if it recurs.
