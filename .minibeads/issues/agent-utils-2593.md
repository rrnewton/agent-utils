---
title: 'foreign-cleanup-census-deadline-flake: external_cleanup_reaches_session_and_generation_members fails under parallel load because the census did not converge before its deadline'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T09:15:00-05:00
updated_at: 2026-11-30T09:15:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `foreign::ownership::tests::external_cleanup_reaches_session_and_generation_members` failed in 8 of 14 parallel library runs on 2026-11-30 with:

    3 process(es) signalled; the census did not converge before the deadline

It panics at the assert on `foreign/ownership.rs:4189`, right after `kill_harness_tree(&record, None, false, false, Some(Duration::from_secs(5)))` (line 4188; the test begins at line 4147). The kill itself worked: all three members of the tree were signalled. The verdict comes from `report.converged`, and `kill_harness_tree` sets it only if its census rounds find no new member before `census_deadline`, which is half the bound (2.5 s of host wall time). On a loaded host the rounds take longer, and the window closes first.

The runs: release build of main as the gate's `rust.agentctl.test` step builds it, 316 test threads (the default), TMPDIR in a fresh `/dev/shm` directory as the step sets it, host load1 160 to 230. Of the 14, 11 ran every library test; 5 of those carried a scratch change to one `subagents` test, which this test does not touch. The other 3 skipped only the `subagents::` tests. In the 7 kept gate logs of that step (4 test threads), it passed every time.

# Design

- Find what decides the verdict: the 2.5 s census window inside `kill_harness_tree`, or a slow `/proc` scan under load. Test the behaviour, not the speed: every member is signalled, and every member is gone.
- Wait on that condition with a generous hang backstop that only reports a hang (rule 346). If convergence within a bound is the product behaviour under test, drive the bound with the test's own clock or an explicit signal, not host wall time.
- If the test cannot be made condition-based promptly, disable only this test with `#[ignore]`, naming this issue, and keep the issue open for its return.

# Acceptance Criteria

- The test passes repeatedly in a full parallel library run at the default thread count: 5x unloaded and 5x under a CPU quota, plus on a hot host at load1 >= 237 where one is available. Record load1 per run in Notes.
- No verdict in the test is decided by a wall-clock window racing parallel load; any remaining duration is a hang backstop only.
- It still shows that external cleanup reaches the session and generation members, and that every member is gone afterwards.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, found during the `#2575 agentctl-lib-tests-parallel-flake` runs; the number is from coordb. Related: `#2575`, `#2563`, owner rule 346. cl-flaketriage keeps the run logs.
