---
title: 'census-lsof-test-real-wall-budget: the bounded-lsof census test runs lsof under a real 22-second wall-clock limit, so it fails on a hot host'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
- tests
- hot-machine
- flake-triage
created_at: 2026-12-04T23:10:00-05:00
updated_at: 2026-12-04T23:10:00-05:00
---

# Description

`py/wrkslots/tests/test_lifecycle.py::test_bounded_lsof_reports_installed_binary_file_and_alias_matches` runs `/usr/bin/lsof -nP -Fpcfn -a -p <pid> +D <dir>` through `wrkslots._run_same_uid_command` with a real 22-second budget (`_ReadOnlyCommandBudget.start(timeout_seconds=22, ...)`). On a loaded host lsof can take longer than that, and the test fails with "wrkslots.cli.Refusal: privileged read-only census exceeded 21.9997s".

That happened in gate run 1796441675508259190-4e38eac7 on 2026-12-04, in step `python-lifecycle.host.shard-1` (1 failed, 98 passed), at step load1 146 to 190. The change under test touched no Python code. Owner rule 346: no wall-clock budgets in gating checks.

The same file has the 22-second budget in two other tests. `test_batch_census_isolated_real_file_alias_mapping_and_socket` has three sites, but it is already quarantined under #1267. `test_batch_inode_and_maps_census_refuse_incomplete_evidence` replaces the command with a fake that returns at once, so the budget never runs out there.

# Design

The test checks what lsof reports for the fixture's holder, not how fast lsof answers. Inject the budget or the clock, or use a fixture that cannot make lsof run long, and never give it a real 22-second wall limit. If the product's timeout path needs a test of its own, that test injects its clock. The test keeps its lsof flag and output assertions.

# Acceptance Criteria

- The test has no real wall-clock budget: it injects its budget or clock, or uses a fixture that cannot run long.
- It passes 5 of 5 at CPUQuota=25%, and in a full gate on a host above 75% CPU.
- It is listed in #1267's case list. It is quarantined under #1267 only if it fails again before this lands.

# Notes

Filed at coordb's request (P2, rule 346) from cl-flaketriage's reading of the c510f825e gate row (#2792 change 2, a Rust-only change). The number was pre-assigned by coordb. Related: #1267 (wrkslots-load-robust), #1740 (host-census-wallclock-bound), #2082 (wrkslots-census-diagnostics).
