---
title: 'wrkslots-census-test-live-cpu-seam: the census binding-deadline tests freeze the census clocks but not the live child CPU read, so a 0.3 s CPU limit applies for real'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-12-03T13:27:00-05:00
updated_at: 2026-12-03T17:44:00-05:00
closed_at: 2026-12-03T17:44:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `python.wrkslots.shard-15` failed twice on 2026-12-01, on gates of heads 2ff1df3da0 and 245c1f780a. Both shard steps ran at the same time, in one hot hour, and both heads also went red on rust.agentctl.test in that hour. Both failures are in `py/wrkslots/tests/test_census_binding_deadline.py::test_costly_binding_peer_does_not_prevent_cheap_subject_next_turn`, line 327, in the second turn: `assert second["zz-cheap"].status == "complete"` saw `'partial'`.

The test gives each census turn `wall_seconds=0.3`, which `_CensusBudget.start` uses as the census CPU limit. `_StartGatedClock` (#1191) freezes `time.monotonic`, `cli._process_cpu_seconds` and `cli._wall_now` until the costly subject's delayed open has started. In the second turn the order rotates to zz-cheap, then aa-costly, so zz-cheap binds, walks and finalizes while that clock stands still.

`_run_audit_cache_worker` is the forked worker behind both `_audit_cache_root_identity` and `_resume_audit_cache_root`. It also polls the child's real CPU through `cli._live_pid_cpu_seconds(pid)`, which reads the child's stat file, and it raises the census timeout once `deadline.cpu_elapsed() + live >= deadline.cpu_limit`. The test does not gate that seam, so zz-cheap's worker child is measured in real CPU against 0.3 s.

The child is forked from a pytest of about 830 MiB, so its CPU includes copy-on-write faults, the descriptor-close sweep, the work and the JSON encoding. When it crosses 0.3 s, the finalize turn times out, and `_AuditCacheTimeout` with `finalize=True` gives exactly `'partial'`.

The live child read arrived with #2219 (cc2a7593f). Since then there have been 2 shard-15 reds in 203 full-selection gates that ran steps, both in that one hour. The product's live child CPU check is right; only the test double misses it.

# Design

- `_StartGatedClock` also gates `cli._live_pid_cpu_seconds`. While the clock stands still it reports 0.0, and after that it reports the real reading. Then every budget input in the file follows the same gated clock.
- The costly child sleeps in its delayed open and burns no CPU, so its cancellation path is unchanged.
- `test_twelve_real_roots_stop_binding_at_the_default_five_second_deadline` has the same gap under its own fake clock. It advances 0.1 s per binding start against a 0.5 s allowance, so at the fifth binding a real live reading of 0.1 s would trip before that child logs its open. That test's fake clock also covers the live read: no CPU elapses in its model.
- Every assertion stays as it is.

# Acceptance Criteria

- `_StartGatedClock` gates `cli._live_pid_cpu_seconds` alongside the three seams it already patches.
- The twelve-roots test's fake clock covers `cli._live_pid_cpu_seconds` too. No test in the file that fakes the census CPU seam (`cli._process_cpu_seconds`) leaves the live child read real.
- Deterministic injection, red then green: make the live child read report 0.31 s during the second turn. The current file then fails line 327 with `'partial'`, and the fixed file passes.
- `test_census_binding_deadline.py` passes 10 of 10 rounds, and the rest of the file's tests pass unchanged. Record load1 per round in Notes.

# Notes

Filed 2026-12-03 by cl-flaketriage for coordb; the number is from coordb. Found in the frequent-red-steps triage of 2026-12-03. The 6 older shard-15 reds that week (2026-11-27 and 2026-11-28) all predate #2219: four were the #2065 census-budget known red, and one head had all 16 wrkslots shards red. Other tests in the file still pass real one- or two-second legacy deadlines (the binding-child descriptor, pidfd-setup and descheduled-child tests); none has been red, and they are outside this issue. Related: #1191 (the start-gated clock), #2219 (CPU-time census budgets), #1267, #2746 (the same family of test clocks), owner rule 346.

Evidence before the gate, 2026-12-03 (a scratch runner and plugin, never committed; every run in a no-new-privileges wrapper). Forced reading: a pytest plugin made `cli._live_pid_cpu_seconds` return 0.31 s while the second turn's finalize worker ran, in `test_costly_binding_peer_does_not_prevent_cheap_subject_next_turn` alone. The current file failed line 327 with `assert 'partial' == 'complete'`, and the 0.31 s reading was consulted once. The fixed file passed: the second turn's finalize worker polled the gated seam twice, and both polls were held at 0.0 because the clock still stood still, so the 0.31 s reading was never consulted. Same result on two runs of each.

CPU quota: each round of the whole file ran in its own user scope with a CPU quota. The current file passed 5 of 5 rounds at 20% and 3 of 3 at 5%, so a quota does not reproduce this failure: it throttles wall time but adds no CPU time, and the census budget here is CPU time. The fixed file passed 10 of 10 rounds at 20% and 3 of 3 at 5%. Each round ran the file's 12 default tests; `test_persisted_root_validation_does_not_start_after_deadline` stays load-quarantined by default (#2065) and was deselected, as in gates. load1 per round, start/end: fixed at 20%: 149/148, 148/147, 147/150, 150/148, 148/145, 145/142, 142/141, 141/149, 149/147, 147/153; fixed at 5%: 153/167, 167/157, 157/150; current at 20%: 168/163, 163/176, 176/170, 170/166, 166/162; current at 5%: 150/158, 158/154, 154/149. The host stayed between 141 and 176 on 316 hardware threads, so these rounds were busy but not hot (load1 237 or more); the forced reading is the deterministic evidence. The code commit changes `py/wrkslots/tests/test_census_binding_deadline.py` only (+17 -3). mypy with the repository's strict flags: no issues in the file.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: landed on main as ced1bf3e6 (the test change) and 2435af30e (these Notes). They replay the gated tree of 41a42682d, and the change's files are identical to it. That tree passed its gate: 75 steps, none failed, incomplete or known-red; `python.wrkslots.shard-15` passed in it (158 passed, 10 skipped). `_StartGatedClock` and the twelve-roots test's fake clock now cover `cli._live_pid_cpu_seconds`, so no live child CPU spends a census allowance before the clock runs. Every assertion is unchanged. The product's live child CPU check (#2219) is untouched; a test that it IS counted is a follow-up.
