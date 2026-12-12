---
title: 'census-lsof-test-real-wall-budget: the bounded-lsof census test runs lsof under a real 22-second wall-clock limit, so it fails on a hot host'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- tests
- hot-machine
- flake-triage
created_at: 2026-12-04T23:10:00-05:00
updated_at: 2026-12-05T00:26:00-05:00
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
- (Folded in 2026-12-05.) The same holds for #2065's `test_lifecycle.py::test_batch_census_two_selected_trees_cannot_mask_socket_holder`, and its dated quarantine is removed.

# Notes

Filed at coordb's request (P2, rule 346) from cl-flaketriage's reading of the c510f825e gate row (#2792 change 2, a Rust-only change). The number was pre-assigned by coordb. Related: #1267 (wrkslots-load-robust), #1740 (host-census-wallclock-bound), #2082 (wrkslots-census-diagnostics).

2026-12-05 (cl-flaketriage): raised to P1. The test failed the same way three times tonight on two unrelated heads: gate 1796441675508259190-4e38eac7 on c510f825e, then gate 1796444554703032682-091eccd2 and alone in its rerun 1796447066474548401-421dc0f5, both on b0d212762. load1 was 146 to 243 across the three runs. The case is being quarantined under #1267 until this lands.

Production check (read-only): wrkslots' own state and logs on this host hold no "privileged read-only census exceeded" refusal. That covers the project's event log and active and archived records, and the per-user wrkslots state and validate-teardown logs. But this host's slot records and event log have not changed since 2026-11-16, so no wrkslots removal has run here since then, and the absence is weak evidence. The 22 s is also the test's own budget, not production's. `_VALIDATE_REMOVE_BATCH_CENSUS_SECONDS` in `py/wrkslots/cli.py` was raised from 22 to 120 seconds, with 60 more per further slot in a batch, because 22 s is less than one privileged census at load average 42 and above (the comment above the constant). Other census bounds are 30 s (`_RETAINED_HANDLE_CENSUS_SECONDS`) and 60 s (`_ABSENT_PROCESS_CENSUS_SECONDS`). So the test is stricter than any production census bound found in the file.

2026-12-05: #2065's lifecycle case `test_lifecycle.py::test_batch_census_two_selected_trees_cannot_mask_socket_holder` is folded into this fix. It has the same pattern, a real host census under a 22 s wall-clock budget (46.5 s at load in its gate). Its dated quarantine under #2065 ran out on 2026-12-05 and is extended to 2026-12-12 ('fix not landed, #2065 open'). If the fix is not in by 2026-12-12, the case goes back to the liaison; there is no silent extension. The fix's acceptance covers both cases.

2026-12-12: fix prepared. Bounded-lsof already pinned lsof to its one holder (`-p <pid> +D`); its 22 s becomes a 600 s hang backstop (the #1765 pattern), readiness and shutdown waits likewise. Two-selected-trees: the snapshot was already pinned to the holder, and now the socket proof's same-UID world is pinned to the fixture too (the proc-status socket cases' pattern), so host churn and non-dumpable neighbours add no gaps or privileged scan; root commands stand in as same-UID over those own entries (a test run refuses sudo, #2685; without this the clear census failed the sudo guard); each census gets its own 600 s hang backstop; both quarantines removed; both cases listed in #1267. Evidence: 5 passed solo, and 5 of 5 runs at CPUQuota=25% (all five cases each run). Remaining acceptance: a full gate on a host above 75% CPU, sequenced by the coordinator; this issue stays open until that row exists.
