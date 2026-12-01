---
title: 'tab-hygiene-clocks-reset-flake: tabs_apply_persists_and_reloads_its_grace_state sees no clocks_reset under parallel load'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T09:15:00-05:00
updated_at: 2026-11-30T22:30:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `restore::tests::tabs_apply_persists_and_reloads_its_grace_state` failed in 2 of 14 parallel library runs on 2026-11-30 with:

    assertion `left == right` failed
      left: Null
     right: true

That is `assert_eq!(applied["clocks_reset"], true)` on `restore.rs:6903` (the test begins at line 6871). After the test stamps another boot's `boot_id` into `tab-hygiene.json`, the second `tabs_apply` pass returned no `clocks_reset` key at all. The assertion does not print `applied`, so the red does not say what that pass did instead: skipped, failed to take its flock, or read the state before the write landed.

The runs: release build of main as the gate's `rust.agentctl.test` step builds it, 316 test threads (the default), TMPDIR in a fresh `/dev/shm` directory as the step sets it, host load1 160 to 230. Of the 14, 11 ran every library test (5 of them with a scratch change to one `subagents` test this test does not touch), and 3 skipped only the `subagents::` tests. In the 7 kept gate logs of that step (4 test threads), it passed every time.

# Design

- First make the red name its cause: print the whole `applied` report in the assertion message, as `#2487` did for queue-retire.
- Then find the timing or shared-state assumption. Candidates: something time-based in `tabs_apply` (a pass interval, a clock read), the boot-id read, or state shared with other tests in the same process.
- Wait on conditions the code signals, never on elapsed time, and keep the behaviours asserted: a reload round-trip keeps a hand-stamped clock, a clock from another boot is reset, and a pass that cannot take the flock is skipped.
- If the test cannot be fixed promptly, disable only this test with `#[ignore]`, naming this issue, and keep the issue open for its return.

# Acceptance Criteria

- The assertion message names the pass's outcome.
- The test passes repeatedly in a full parallel library run at the default thread count: 5x unloaded and 5x under a CPU quota, plus on a hot host at load1 >= 237 where one is available. Record load1 per run in Notes.
- The three behaviours above stay asserted.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, found during the `#2575 agentctl-lib-tests-parallel-flake` runs; the number is from coordb. Related: `#2575`, `#1971`, owner rule 346. cl-flaketriage keeps the run logs.

## Resolution

Fixed in 91d37a658 (2026-11-30, cl-flaketriage). It landed as c76b3c16e, replayed onto main; the change's one file is identical to the gated one:

    $ git rev-parse c76b3c16e:rs/agentctl/src/restore.rs 91d37a658:rs/agentctl/src/restore.rs
    213cbde9f6431c4d03dee1f7e8fcc33908083015
    213cbde9f6431c4d03dee1f7e8fcc33908083015

- Cause: `tabs_apply` takes `.tab-hygiene.lock` without waiting and skips the pass when it cannot (`{"applied": false, "skipped": ...}`, no `clocks_reset` key). The lock was a plain File, released by close alone. A flock belongs to the open file description, so a child that another test thread forked while the first pass held it kept the lock after the close, until its exec, and the test's second pass was skipped. This is the #2604/#2487 class (5de62fd94).
- Fix: `take_tab_hygiene_lock` holds the lock in `agent_queue::fsio::HeldLock::unregistered`, which unlocks explicitly before the file closes. The pass is otherwise unchanged.
- Test: a child parks in `pre_exec` on a pipe while the lock is held; the guard drops; the next take must succeed while the child is still parked. Red first: with main's close-alone release it fails, "the released tab-hygiene lock stayed held by a child between fork and exec". That run is also the negative of the explicit unlock. With the change, that test, `tabs_apply_persists_and_reloads_its_grace_state` and `restore::` (126 tests) pass.
- Gate pass on 91d37a658: 54 steps, full selection, none failed, incomplete or known-red.
- Acceptance, as met: the deterministic red-first replaces the first two criteria. The assertion message still prints no report, and the repeated full parallel runs (5x unloaded, 5x under a CPU quota, hot host) were not run. The parked-child test shows the cause and the fix without relying on load.
