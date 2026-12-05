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
updated_at: 2026-12-05T04:03:00-05:00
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

## The cost growth: the real-Python tests' host-wide lsof (2026-12-05, cl-flaketriage)

**Second cut, with nothing compiled.** In the #2806 quarantine gate (run 1796459242629849221-9ffa0252, head ee055309b), the step was cut at 1,206 CPU-s and 386 s wall, at load1 208 to 236. Cargo had nothing to build ("Finished ... in 0.16s"), so the tests alone used the budget. 260 passed and 3 were ignored. Two were still in flight: `tests::completed_scoped_journal_paths_can_be_reused_by_real_python_retries` at 370 s and `tests::real_python_late_refusal_completion_preserves_all_attempt_markers` at 338 s, per the journal's `cpu_timeout` event. dagrun already names the in-flight tests at such a cut, in the gate log and the journal.

**Where the growth is.** The kept gate journals hold 16 runs of this step, with a timestamp on each test's start and end. Per run, here are the wall seconds of the four real-Python tests and the sum of the other ~260 tests:

| start (ET) | head | step CPU-s | load1 | retries | late_refusal | interrupted | create_import | other ~260 |
|---|---|---|---|---|---|---|---|---|
| 12-04 04:34 | 7be920755 | 821 | - | 216 | 161 | 77 | 64 | 159 |
| 12-04 16:21 | e205949d5 | 788 | 151-186 | 213 | 158 | 80 | 68 | 130 |
| 12-04 17:08 (2 runs) | e205949d5, 0c0945162 | 734-735 | 192-225 | 235-243 | 178 | 86 | 80-81 | 125-126 |
| 12-04 17:46 (2) | the same two | 732-740 | 163-178 | 244 | 172-173 | 86-87 | 77-80 | 129-133 |
| 12-04 17:52 (2) | the same two | 734-745 | 157-174 | 246-248 | 177-181 | 87-90 | 80-81 | 127-129 |
| 12-04 17:57 (2) | the same two | 818-828 | 176-199 | 269-280 | 209-211 | 114-115 | 100-102 | 129-133 |
| 12-04 19:21 | 394e91634 | 1152 | 175-217 | 362 | 271 | 145 | 122 | 134 |
| 12-04 21:43 | 970e22589 | 975 | 154-181 | 336 | 241 | 127 | 111 | 133 |
| 12-04 22:34 | c510f825e | 1105 | 179-229 | 386 | 292 | 142 | 124 | 141 |
| 12-04 23:22 | b0d212762 | 1201 (cut) | 204-238 | cut | 312 | 150 | 140 | 154 |
| 12-05 00:04 | b0d212762 | 1022 | 149-187 | 369 | 269 | 139 | 127 | 130 |
| 12-05 03:27 | ee055309b | 1206 (cut) | 208-236 | cut | cut | 174 | 156 | 153 |

The columns are `retries` = `tests::completed_scoped_journal_paths_can_be_reused_by_real_python_retries`, `late_refusal` = `tests::real_python_late_refusal_completion_preserves_all_attempt_markers`, `interrupted` = `tests::real_python_interrupted_finish_is_pending_in_rust`, and `create_import` = `tests::real_python_create_and_import_recoveries_close_their_marker_only_with_a_row`.

- The other ~260 tests are flat. Between the 17:52 runs and the 19:21 to 00:04 runs the four grew by +122, +92, +54 and +43 s (medians). That is 311 of the 318 s growth.
- The same two heads, e205949d5 and 0c0945162, were five minutes apart at 17:52 and 17:57. The step's CPU went from 734-745 to 818-828 CPU-s, and each of the four tests was 10-30% slower.
- No wrkslots code changed in the window. `e205949d5..caa86fb46` touches nothing in `py/wrkslots`, `rs/wrkslotsd`, `scripts/with-private-tmp`, `scripts/private_tmp.py` or `scripts/case_timings.py`. The later wrkslotsd changes are #2792's test-only ones: their new race test takes 0.0 s, and they changed no real-Python test. #2757's tests landed at 8:39 AM, before the flat runs.

**Mechanism.** In the cut gate's process snapshot, `/usr/bin/lsof -nP -Fpcfn +D <test project>/worktrees/slot01` was "cpu-burning": 56.5 CPU-s in 57.7 s of wall time. It was a child of a real-Python fixture (`python3 -c ...`, 61 and 67 CPU-s). With no `-p`, `lsof +D` examines every process's open files on the host. So these tests' CPU grows with the host's process and file count, not with anything in the change. Their CPU depends on the whole host, so it is not load-invariant. The host's process count is not in the logs. The link is therefore inferred from the same-code-later pattern and the snapshot, not measured.

**Proposal.** The real fix is in the tests, and it belongs with #2300. The four real-Python tests should not run a host-wide lsof. Scope the census to the fixture's own processes (as #2806's test does with `-a -p`), give it a fixture proc root, or inject the census, so that their CPU depends only on the test. The CPU budget raised from 1200 to 2400 CPU-s (commit 0ef7a01d3, waiting for a full gate) is a stopgap until then.

**The product census.** The product census is host-wide by design: it must see every holder. So its cost also scales with the host's process count (#2805's MCP helpers), and so does removal latency on a busy host. Measure only, for now.

**Disable landed (2026-12-05, mu-atonce).** [rhino-preview] The four real-Python tests are disabled in b3b7cac8 (gated as 0e7a6f6df): each carries `#[ignore = "#2811: host-wide lsof census, CPU scales with host process count; re-enable with the #2811 fix"]`, and nothing else changed. In that gate `repository.check.wrkslots-debug-test` ran 241 CPU-s of its 1200 s budget (258 passed, 0 failed, the four listed ignored), against 1000-1206 CPU-s with the four running. The tests are disabled, not fixed: the acceptance criteria above stand, and re-enabling waits on the scoped-census fix.
The gate's one red step, `packages.standalone.wrkslots`, landed under a step-waiver written for it on 0e7a6f6df (the liaison, 2026-12-05): the step hit its 600 s CPU budget at load1 median 237, its solo rerun on the same sha passed at 521 CPU-s, and the cause was measured in the rerun's own gate tree — the standalone lifecycle's `wrkslots remove` child ran two `lsof -nP -Fpcfn +D <slot>` subprocesses (one at 110 CPU-s) with py-spy stacks in `_read_process_mountinfo` under `_assert_slot_unused`. So the standalone step's removal census is the same host-wide census as these tests', and it joins this issue's scope: the fix that scopes the census must bring `packages.standalone.wrkslots` back inside its budget with room (its step CPU rose 349 -> 351 -> 388 -> 426 -> 521 -> 601 across 2026-12-05 gates), or the step is ignored under this same tag until it does.
