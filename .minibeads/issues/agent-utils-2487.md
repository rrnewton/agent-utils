---
title: 'queue-retire-test-hides-outcomes: the agentctl queue-retire test asserts that every entry was retired without printing the outcomes, so its one red names no cause'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
created_at: 2026-11-28T13:08:00-05:00
updated_at: 2026-11-30T20:21:00-05:00
---

# Description

`rs/agentctl/src/queue_retire.rs::tests::dry_run_lists_without_moving_and_all_pending_takes_every_lane` failed in one gate (head 668e988f, `rust.agentctl.test`, 2026-11-27) with:

    assertion failed: all.iter().all(|e| e.outcome == "retired")

The assertion does not print the entries, so the log cannot say which entry was not retired, or what its outcome was.

The test is single-threaded on a private temp queue (`temp_queue()`: the temp dir plus pid and a counter). Nothing in the log points to a shared resource.

# Design

- Step 1: make the assertion print every entry with its outcome (`assert!(..., "{all:?}")`; `RetireEntry` derives `Debug`), so the next red names its cause.
- Step 2, after the next red, or after a deliberate repro: fix what it shows.
- No wall-clock budget.

# Acceptance Criteria

- Step 1: the assertion message lists each entry's id and outcome.
- Step 2: the named cause is fixed, or shown to be a product defect and filed.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), from the 48-hour triage of `rust.agentctl.test` reds. Log read: the console gate log in that lane's scratch directory.

2026-11-30, cl-flaketriage, during the `#2575 agentctl-lib-tests-parallel-flake` runs: with this issue's outcome printing in place, the red now names its cause. The test failed in 4 of 14 parallel library runs on 2026-11-30 (release build of main as the gate's `rust.agentctl.test` step builds it, 316 test threads (the default), TMPDIR in a fresh `/dev/shm` directory as the step sets it, host load1 160 to 230) at `queue_retire.rs:222`, with the same entries every time: `msg-2` (lane `inbox.v2`) `"retired"`, and `msg-1` (lane `inbox`) `"tombstoned"`. `"tombstoned"` maps from `CancelOutcome::Pending` of `agent_queue::queue::cancel` (`queue_retire.rs:130`): the cancel left a tombstone instead of setting the item aside, and the test's all-retired assertion does not accept that. In the 7 kept gate logs of the step (4 test threads) it passed every time.

## Resolution

Fixed in 5de62fd94 (2026-11-30, cl-flaketriage), the same change as #2604.
- Step 1 (the assertion lists each entry with its outcome) was already on main; the reds of 11-30 printed the entries. One entry was "tombstoned" rather than "retired".
- Step 2, the cause: `queue::cancel` takes the delivery lock without waiting, to set the item aside. While another thread's child sat between fork and exec still holding a previous `lock_delivery` description (released by close alone), that take failed. `cancel` answered `Pending`, and `queue_retire` reported "tombstoned". The mechanism is shown deterministically by the agent-queue test that landed with the fix (red on main, green with it); no queue_retire-specific repro was run.
- Fix: `lock_delivery` returns `fsio::HeldLock::unregistered`, which unlocks explicitly on release (see #2604's Resolution for the gate, the cold review and the evidence). `queue_retire::` passed 20/20 alone and in 5/5 full library runs with the fix.
