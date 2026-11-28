---
title: 'census-deadline-wall-clock: the validate-batch census-deadline test asserted an 8 s wall-clock rollback reserve'
status: closed
priority: 2
issue_type: bug
labels:
- wrkslots
- tests
- hot-machine
created_at: 2026-11-28T14:10:00-05:00
updated_at: 2026-11-28T17:03:36-05:00
closed_at: 2026-11-28T17:03:36-05:00
---

# Description

`wrkslots/tests/test_lifecycle.py::test_validate_batch_census_deadline_restores_seals_before_outer_bound[fresh]` (an ordinary, non-unit-proof validate batch) asserted `rollback_seconds < rollback_reserve` (8.0 s, wall clock). On a hot host the rollback took longer than 8 s and the test failed while the product behaved correctly. Measured during #2392 wrkslots-validate-unit-proof receipts: 15.5 s at load1 ~300 in the slice receipt at f9dd13d3. In head-pinned lone runs, 5 of 5 failed at 5fb1ba6a (load1 261-365) and 2 of 5 at afe932e9 (load1 267-291). Owner rule 346 forbids wall-clock budgets in gating checks.

# Design

Check the order and the outcome of the rollback after an expired census deadline, not its duration.

# Acceptance Criteria

- The test contains no wall-clock bound on the rollback. It passes on a host above 75% CPU, and it still fails when a seal is not restored or a fence is left.

# Notes

## Resolution

Already fixed on main by 34fc096e (#2065 hot-host-census-tests, 2026-11-28 7:41 AM ET), before this issue was filed. That commit replaced the perf_counter timing with census-call counts and a fake-clock deadline check, kept every outcome check, and took the test out of the load quarantine. The failures above came from branches based before it.

Evidence after the rebase of the #2392 slice onto main (f057e999, which contains 34fc096e):
- the test passed in the slice receipt slice5-fx0203 at d0f1cc05 (the same 211 lifecycle ids: 184 passed, 27 skipped by name as #2465 lifecycle-recovery-cases-outside-gates, 0 failed);
- py/wrkslots/tests/test_lifecycle.py on main no longer mentions rollback_seconds or rollback_reserve.

Closed as fixed by 34fc096e; no further change is needed.
