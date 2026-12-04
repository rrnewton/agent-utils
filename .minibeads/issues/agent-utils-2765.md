---
title: 'dagrun-proccpu-native-exited-leader-red: rust.dagrun.test went red once on proccpu::tests::native_exited_leader_with_live_worker_remains_measurable'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- dagrun
- tests
- flake-triage
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T01:35:00-05:00
---

# Description

`rust.dagrun.test` went red once in 48 hours, on the gate of head e8ca72e8e (2026-12-03): `proccpu::tests::native_exited_leader_with_live_worker_remains_measurable` panicked. No issue names it.

The other proccpu red, `an_off_cpu_stall_does_not_use_up_the_scan_budget` (2026-12-02), is covered by #1595 and #2737.

# Design

- First a pre-fix check: does the red come from that head's own change, or from main?
- Then reproduce under a CPU quota, inside a scratch scope.
- If it is load-sensitive, fix the timing or measurement seam so the test waits on its condition (owner rule 346), with the assertion unchanged.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- If load-sensitive: a red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Staffed with cl-flaketriage. Related: #1595, #2737, owner rule 346.

2026-12-04 (cl-flaketriage), the pre-fix check, read-only (git history, the gate ledger and kept gate evidence):
- The red head e8ca72e8e changed only wrkslots, Python test and doc files, nothing in dagrun or testrun-core. The same head passed on its next gate.
- The panic was at proccpu.rs:1377:34, the post-work `reader.seconds().unwrap()`: `Err(Unavailable("malformed stat"))`. An identical red, at the same line with the same error, hit gate head db4ceb4e6 on 2026-11-28. These are the only two reds of this test in the kept evidence.
- That call follows `snapshot = None`, so it takes a fresh snapshot, which reads the stat of every task in /proc. In both red trees, one task anywhere on a busy host being reaped while its stat was read (the kernel prints ppid 0, pgrp -1, session -1) failed the whole snapshot as "malformed stat".
- That case is #1595/#2737 (419f439ca..6b61cc06a): `stat()` returns the released form for that record, and every read treats it as gone. Those commits landed after this red, and neither red head contains 419f439ca. In the 23 full gates since, rust.dagrun.test had no red.
- So the observed red is covered by #1595. A CPU-quota repro does not fit that cause: it needs another task on the host to be reaped during the scan, not CPU starvation.

The rule-346 fix, test-only, both editions. The same test (Rust `native_exited_leader_with_live_worker_remains_measurable`, Python `test_native_exited_leader_with_live_worker`) waited at most 5 s of wall time for the exited leader to show Z, a speed budget in a gating test. The leader thread's exit has no event to wait on (its pidfd polls readable only once the whole group has exited), so both still poll its state, now under a 120 s hang timeout (`NATIVE_HANG_TIMEOUT`, `_NATIVE_HANG_TIMEOUT_S`) with a message naming the wait. Every assertion about the reader is unchanged.

The fixture's output wait had the same budget: every native test reads its fixture's lines through `Native::line()` (Rust) or `_line()` (Python), and both failed if the next line took 5 s. The line is the event, so both still wait on it, now under the same 120 s hang timeout. Every assertion about the reader is unchanged. The Python native tests' exit waits had the same budget: 18 waits for a fixture (or a setsid helper) to exit used a 5 s timeout, three of them gating asserts (`assert child.wait(...) == 0`) and fifteen plain waits, in cleanup or before a test checks that the process has gone, where a hot host could turn a pass into a timeout. All 18 now use the same hang timeout. The Rust native tests already kill and wait without a budget.

The Python setup steps had the same kind of budget: the fixture build (`cc`, 30 s) and the PID-namespace probe (`unshare`, 10 s). Both now use the same hang timeout. The namespace test's nested pytest run builds the fixture and waits on it under that timeout, so its own stop moved from 180 s to 4 x the hang timeout. The Rust fixture build has no timeout.

This is a correct-by-construction rule-346 fix: the old 5 s budgets were not shown red, and no old-code round was run.

Follow-ups, not changed here:
- (follow-up) The Rust native tests call `reader.seconds()` once. The Python ones retry a "scan deadline" refusal for up to 30 s (`_seconds`, #389).
