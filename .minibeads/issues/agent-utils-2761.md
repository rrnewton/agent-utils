---
title: 'wrkslotsd-validation-oracle-driver-race: parallel tests share and delete one per-process Python driver file and panic on empty JSON'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`oracle()` in `rs/wrkslotsd/src/validation_recovery.rs` (around line 3562) writes the Python driver to `temp_dir()/wrkslotsd-validation-driver-{pid}.py`, named per process, and deletes it after each call. The same pattern appears at three more sites. Parallel lib tests therefore share, truncate and delete one file. A Python that starts on an empty driver exits 0 with empty stdout, and the caller panics with an `oracle json` EOF. `targets_match_python` went red in 2 of 4 full runs under load, and is green alone.

# Design

- Give each call its own driver file (pid plus case plus an atomic counter), or write it once per process (a `OnceLock`) and stop the per-call deletes.
- On a JSON-parse failure, print the child's stderr and stdout.
- Test-only change.

# Acceptance Criteria

- The oracle tests run in parallel without sharing a driver file, shown by a test that runs several oracles concurrently and checks every driver path is distinct or written once.
- A JSON-parse failure message includes the child's output.
- `targets_match_python` passes repeated full parallel runs under load.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with cl-flaketriage.
