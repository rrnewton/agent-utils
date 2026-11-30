---
title: 'agentctl-typed-prompt-commit-lock-quarantine-flake: a_typed_prompt_whose_commit_lock_failed_is_quarantined_by_the_next_drain_without_retyping sees its send never reach the paste gate'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T13:49:00-05:00
updated_at: 2026-11-30T13:49:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `agent::tests::a_typed_prompt_whose_commit_lock_failed_is_quarantined_by_the_next_drain_without_retyping` failed in 1 of 13 full parallel library runs on fc5e3f13b on 2026-11-30 (run `base-5` of the `#2604` baseline: default 316 threads, no CPU quota, load1 181 to 183). It did not fail in 24 runs on the `#2575` change or in any retained gate log.

It panicked in its helper `send_typed_then_fail_queue_lock_retake` at `agent.rs:9217` on that tree: `assert!(entered, "submission never reached its first input")`. The helper sends the prompt on a scoped thread, with `lock_timeout: Some(50 ms)` under a `PasteGateRuntime` over a `FakeRuntime`. It then waits up to 120 s for the paste gate to see the first input. It never did. So the send ended before typing, and the helper asserts `entered` before it looks at the send's result. The red therefore does not say why the send stopped.

In the same run, `#2604`'s `cancel_during_a_readiness_wait_stays_cancelled_and_is_not_written_back` also failed: a lock wait met `WouldBlock` and gave up at once. With a 50 ms lock bound, the same brief holder of a queue or target lock would end this send before it types. That shared cause is not yet shown.

# Design

- First make the red name its cause: when `entered` is false, report the send thread's result in the assertion message (join the thread before asserting).
- Then test the `#2604` idea, since `#2604` and `#2487` are queued together: if a forked child holding a closed lock description is the brief holder, the explicit unlock before close fixes this test too. If the result names something else, follow that.
- Wait on conditions only. The 120 s wait stays a hang backstop; a lock bound in fake time must not end the send on one `WouldBlock` that a real holder caused.
- If not fixed promptly, disable only this test with `#[ignore]`, naming this issue.

# Acceptance Criteria

- The red, if it recurs, names why the send stopped.
- The test passes 25x in full parallel library runs at the default thread count, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- It still shows that a prompt typed before its commit lock failed is quarantined by the next drain and never typed again.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the robust-tests triage (item 10); the number is from coordb, as a new issue rather than a reopen of `#1430` (agentctl-lib-tests-load-robust, closed), which fixed this family of tests for load before. Related: `#1430`, `#2604`, `#2487`, owner rule 346.
