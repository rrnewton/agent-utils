---
title: 'wrkslots-seal-holder-scan-empty: test_only_wrkslots_processes_of_this_project_can_hold_a_seal_open got no seal holder where its fake process 18 should count'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-11-30T13:49:00-05:00
updated_at: 2026-11-30T13:49:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The wrkslots test `test_only_wrkslots_processes_of_this_project_can_hold_a_seal_open` failed once, in `python.wrkslots.shard-1` on db4ceb4e6 (2026-11-28 4:10 PM ET). That change did not touch `py/wrkslots`. The failing assert was the last one:

    assert wrkslots._other_live_wrkslots_processes(project, proc, targets=("sealed-slot",)) == [18]
    E       assert [] == [18]

The test builds a fake `/proc` with PIDs 10 to 18 and calls the scan on it. The asserts before it passed, including the one that lists 13, 14 and 15.

Likely cause (not yet shown): `_other_live_wrkslots_processes` skips the entry whose PID equals `os.getpid()` (`if pid == own: continue`). The fake PIDs are small numbers, and a test run inside its own PID namespace has a small PID of its own, so when the test process happens to be PID 18 the scan drops fake process 18 and returns []. The other filters cannot drop it, because the fake command line and project are fixed. The run did not log the test's own PID.

# Design

- Show it: run the scan with `os.getpid()` patched to 18 (or the fake PIDs chosen to include the test's own), and show it returns [].
- Fix the test: build the fake PIDs from numbers that cannot be the test's own (skip `os.getpid()`, or use PIDs above `pid_max`). Alternatively pass the PID to exclude into the scan, so the test chooses it.
- Product check: the "skip my own PID" rule is right for real `/proc`; confirm that no caller passes a fake root where that rule would hide a real holder.

# Acceptance Criteria

- A test shows the collision, and the fixed test cannot collide with its own PID.
- The test passes 25x in its shard, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- It still shows that only wrkslots processes of this project, acting on a sealed target, hold a seal open.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the robust-tests triage (item 15); the number is from coordb, as a new issue rather than a reopen of `#1778` (wrkslots-old-seal-fallback-scan-rust-python-divergence, closed 2026-11-19), which last changed this scan. Evidence: the gate evidence log of that run's `python.wrkslots.shard-1` step. Related: `#1778`, owner rule 346.
