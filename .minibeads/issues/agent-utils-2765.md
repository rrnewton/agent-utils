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
updated_at: 2026-12-04T00:14:00-05:00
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
