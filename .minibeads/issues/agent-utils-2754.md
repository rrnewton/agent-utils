---
title: 'wrkslots-census-live-child-cpu-counted-test: no test checks that a running child''s CPU counts against a CPU work budget'
status: closed
priority: 2
issue_type: task
assignee: cl-flaketriage
labels:
- wrkslots
- tests
created_at: 2026-12-03T17:48:00-05:00
updated_at: 2026-12-03T19:01:00-05:00
closed_at: 2026-12-03T19:01:00-05:00
---

# Description

#2219 made the remove and cache-census work budgets count CPU time. That includes a running child's CPU, which is sampled live from the child's stat file, because a child's CPU reaches the process total only after it is reaped. Python reads it through `cli._live_pid_cpu_seconds`, and the Rust mirror through `live_pid_cpu_seconds` in `rs/wrkslotsd/src/audit_state.rs`.

No test checks that this live reading is counted. Other tests reach the read only in passing, with children that finish well inside their budgets. Only `py/wrkslots/tests/test_census_binding_deadline.py` fakes the Python read, and since #2752 it holds the reading at 0.0 until its delayed open starts. No Rust test checks it either. So a change that dropped the live term would pass every test. A child that keeps working without exiting would then run until the wall hang backstop (ten times the CPU limit, at least 300 s) instead of stopping at its CPU limit.

The live reading is used at these sites:
- `_run_audit_cache_worker`, the forked census worker behind the binding, walk, root-validation and finalize turns. It raises the census timeout once `deadline.cpu_elapsed() + live >= deadline.cpu_limit`. A timeout in a binding or walk turn gives the root `'error'`, and one in a finalize turn gives `'partial'`.
- `_communicate_within`, in three checks: the remove-agent-batch item total (`_ItemDeadline`), a command's own CPU allowance when no item is active (for example the nested-Git judgment budget), and a command's own allowance while an item is active. Each kills the command's process group and raises its CPU refusal.
- The Rust mirror `nested_git_run`. It kills the Git child and refuses with "did not finish within N CPU seconds" once its own CPU plus the live reading reaches the allowance.

# Design

- Deterministic tests with an injected live reading. The child under test sleeps, so it burns no real CPU, and only the injected reading can trip the budget. The own-process CPU clock is faked or held still where a site adds it.
- Python injects through `cli._live_pid_cpu_seconds`. Rust needs a test seam for `live_pid_cpu_seconds`, such as a test-only override. The product path stays unchanged.
- Each site gets two cases. A reading at the allowance trips the budget with that site's outcome. A reading just under it does not, and the command or turn finishes normally once the test lets the child end.
- No wall-clock verdict. Waits are on conditions, and the existing hang backstops stay as they are.

# Acceptance Criteria

- Census worker: an injected live reading at the census CPU limit gives `'error'` in a binding or walk turn and `'partial'` in a finalize turn. A reading just under it leaves the root `'complete'`.
- `_communicate_within`: for each of its three CPU checks, a reading that reaches the allowance kills the process group and raises the expected CPU refusal. A reading just under it lets the command finish.
- Rust `nested_git_run`: a reading at the allowance refuses with "did not finish within N CPU seconds". Just under it, the Git child finishes.
- Each new test fails when the live term is removed from its site; record that check in Notes. Each new test passes 10 of 10 rounds.

# Notes

Filed 2026-12-03 by cl-flaketriage for coordb; the number is from coordb. A follow-up to #2752, asked for in its review: #2752 holds the live reading still in the start-gated test clock, so no test was left proving it counts. The Rust mirror is in scope here for parity. Related: #2219 (CPU-time work budgets), #2752, #2065, owner rule 346.

Evidence before the gate, 2026-12-03, every run in a no-new-privileges wrapper with a short basetemp. `py/wrkslots/tests/test_cpu_time_budgets.py` (the 7 existing tests and 12 new cases) passed once and then 10 of 10 rounds, 19 passed each time; load1 per round, start/end: 161/161, 161/161, 161/165, 165/165, 165/166, 166/166, 166/169, 169/169, 167/167, 167/165. `cargo test -p wrkslotsd --lib nested_git` (the 4 existing tests and 2 new ones) passed once and then 10 of 10 rounds, 6 passed each time, load1 165-166. Clippy with the gate's flags (release, all targets, warnings denied) is clean for wrkslotsd, and mypy with the repository's strict flags is clean for the test file.

The removed-live-term check, each edit made alone in a scratch copy and restored after its run (the restored blobs matched the commit):
- census worker (`deadline.cpu_elapsed() + live`): exactly the three at-limit census cases failed, binding, walk and finalize;
- `_communicate_within` item total: exactly the `item` at-allowance case failed;
- `_communicate_within` own allowance: exactly the `own` at-allowance case failed;
- `_communicate_within` item command's allowance: exactly the `item-command` at-allowance case failed;
- Rust `nested_git_run`: exactly `a_live_git_reading_at_the_allowance_refuses_the_command` failed.
Every just-under case passed under every edit.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: landed on main as 4c92463f0 (the tests and the Rust test seams) and 9825ee0bf (these Notes). The change's files are identical to the gated commit 673dd724e. That commit passed its gate: 79 steps, none failed, incomplete or known-red, including all 16 wrkslots Python shards, the 3 host shards, `rust.wrkslots.test`, clippy and the Rust format check. A first gate on the same commit was aborted by a host-wide restart of the user service manager, not by a failure. All four Acceptance Criteria hold. At the allowance, the census worker gives `'error'` in binding or walk and `'partial'` in finalize; `_communicate_within`'s three checks kill the command and refuse; and the Rust `nested_git_run` refuses. Just under, each finishes. Each new test fails when the live term is removed from its site, and passed 10 of 10 rounds. Production code paths are unchanged: the Rust seams are test-only, and outside tests they return the real Git program and CPU readings.
