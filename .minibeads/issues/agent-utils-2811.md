---
title: 'wrkslots-debug-test-cpu-budget: repository.check.wrkslots-debug-test is cut by its 1200 s CPU budget on a loaded host with every finished test passing'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- validation
- hot-machine
- flake-triage
created_at: 2026-12-05T00:40:00-05:00
updated_at: 2026-12-05T00:40:00-05:00
---

# Description

The gate step `repository.check.wrkslots-debug-test` (`cargo test -p wrkslotsd --lib` on the debug profile under `scripts/case_timings.py run-cargo`, `RUST_TEST_THREADS=4`) has a 1200 s CPU budget. In #2804's gate 1796444554703032682-091eccd2 on 2026-12-05, dagrun ended it "CPU-TIMEOUT >1200s cpu" after 408 s wall, at load1 204 to 238. Every test that finished was ok: 261 passed, 3 ignored. One had started but not ended: `tests::completed_scoped_journal_paths_can_be_reused_by_real_python_retries`, the real-Python retry test #2300 measures as expensive. The step also compiled the crate's test build first (60 crates, "Finished ... in 43.22s"), and that build's CPU counts against the same budget.

The rerun of that step on the same commit (1796447066474548401-421dc0f5) had nothing to compile, and it passed: 262 passed, 0 failed, at 1,022 s CPU (85% of the budget) and 382 s wall, load1 149 to 187.

The step is red in 80 ledger rows in all, on 5 heads in the 7 days to 2026-12-05. The budget is too tight for a full gate on a loaded host, or the suite has grown into it. A test step must not fail on its CPU budget when every test it finished passed (owner rule 346).

# Design

Measure the suite's CPU on a quiet build and under load. Then do one or more of these:
- Size the budget from the measurement with room for the build.
- Build outside the timed budget.
- Split the suite.
- Cut the one expensive test's cost (#2300).

A cut by the CPU budget should name the tests it cut. It is not a test failure. Keep the budget as a backstop against a runaway, not as a wall to race.

# Acceptance Criteria

- In a full gate on a host above 75% CPU, the step finishes inside its budget, from a cold test build, 5 of 5.
- A budget cut, if one still happens, is reported as such with the unfinished test named, and is not counted as a test failure.
- The budget and its measurement are recorded in the step's comment.

# Notes

Filed at coordb's request (P1). The number was pre-assigned. The step was waived on b0d212762 because the rerun passed. Related: #1926 (wrkslots shard CPU budgets on a hot host), #2300 (the real-Python retry test's share of the CPU budget).
