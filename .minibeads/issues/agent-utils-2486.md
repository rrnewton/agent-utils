---
title: 'lock-rank-priority-test-timing: the agentctl priority-lock test orders its waiters with millisecond sleeps, so a plain waiter can take the lock before the priority one'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- hot-host
created_at: 2026-11-28T13:08:00-05:00
updated_at: 2026-11-30T17:13:00-05:00
---

# Description

`rs/agentctl/src/subagents/tests/lock_rank.rs::a_priority_manager_takes_a_contended_lifecycle_lock_first_and_waiters_are_visible` failed in one gate (head faa276a2, `rust.agentctl.test`, 2026-11-27).
- Expected `order.first() == "bridge"` (the priority manager first).
- Got `["agent-a", "bridge", "agent-c", "agent-b"]`.

The test paces its contending waiters with sleeps: a `Paced` runtime every 50 ms, and a 30 ms hold after each acquisition. It expects the priority waiter to win as soon as the holder lets go. On a busy host a plain waiter that is already spinning can win first. The ordering it asserts depends on scheduling, not on a condition the lock provides.

One occurrence in the kept logs: the console gate log in that lane's scratch directory.

# Design

- Make the test wait on conditions, not sleeps (owner rule 346).
  - Release the holder only once every waiter is registered and blocked (the test already waits for `waiters_reach(..., 4)`).
  - Assert the lock's guarantee as the product states it: the priority waiter takes the lock before any plain waiter that was waiting when the holder let go.
  - If the product does not guarantee that order, the assertion must match what it does guarantee.
- No wall-clock budget.

# Acceptance Criteria

- The test passes on a busy host without sleeps setting the order.
- `rust.agentctl.test` stays green in a gate.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), from the 48-hour triage of `rust.agentctl.test` reds. Unassigned.

## Resolution

Fixed by ec36c9875 (landed 2026-11-29, #2550), verified on main and closed 2026-11-30 by cl-flaketriage for coordb (liaison 1341: verify, then close).
- The fix: the priority sender registers first. Once it holds its shared rank gate, every ordinary sender defers from its very first rank check, so rank alone decides the order. Before, the priority sender was spawned last, which left the check-then-act window in which an ordinary sender, already past its rank check, could take the lock first on a loaded host.
- The one logged red (gate on faa276a2, 2026-11-27) and the one in the 7-day triage (d0f1cc050, 2026-11-28) both ran on heads without ec36c9875. No 7-day red row of `rust.agentctl.test` is on a head that contains it, except d40afcd33, whose red was that change's own.
- Verification on main 6c1ddbb1f, which contains ec36c9875. Release build as the gate step builds it, TMPDIR in a fresh `/dev/shm` directory, nice 10:
  - the test alone 25/25, at load1 251 to 256;
  - the `subagents::tests::lock_rank` module 10/10, at load1 251 to 254;
  - the whole library 2x at the gate's `RUST_TEST_THREADS=4`, at load1 183 to 305. The test passed in both. One of the two runs had an unrelated red (`chat_event_sink::tests::a_record_the_sink_refuses_for_good_is_dropped_and_the_next_is_still_sent`), reported separately.
  - Every alone and module run had load1 >= 237 at both ends.
- `#1410` (same test) was closed earlier as a duplicate of this issue.
