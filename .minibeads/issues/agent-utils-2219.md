---
title: 'wrkslots-cpu-time-budgets: remove and cache-census work budgets count CPU time, with a generous wall backstop'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
- test-robustness
- hot-machine
created_at: 2026-11-24T13:54:00-05:00
updated_at: 2026-11-28T23:03:23-05:00
closed_at: 2026-11-28T23:03:23-05:00
---

# Description

Several wrkslots operations stop themselves on a fixed WALL-clock budget. On a loaded host (load 150 to 270 on 316 hardware threads), the budget expires while the process is waiting for CPU, not while it's doing too much work. The operation then refuses, and gates go red on code that didn't change:

- `remove` (agent batch): "this remove-agent-batch item used its 60-second budget for work before deletion at the /proc scan after the path fence; nothing in the slot was deleted". Seen on 2026-11-24 in `test_remove_stale_revision.py::test_remove_rebases_when_another_slot_heartbeats_during_salvage` and `test_finish_provisioned.py::test_ignored_only_discard_finishes_and_remove_deletes`. Both pass alone.
- Cache census: "fresh cache finalization exceeded the fixed wall allowance of 5 seconds", plus the other "fixed wall allowance" refusals in the census traversal, root validation and nested-Git judgment. Seen in `test_census_subject_progress.py::test_exact_final_sweep_cost_completes_without_raising_fixed_budget[1024-1025]`.

The owner's hot-machine rule (2026-11-21) says normal work must be designed to run under high load, with cost limits on load-invariant measures (CPU time, instructions). A wall budget that trips under load is the defect, in the product as well as in its tests: a real `remove` on a busy host refuses for the same reason.

# Design

- Each such budget measures the operation's own CPU time (process or thread CPU clock, including children it waits on where that applies), with the same nominal limit.
- A separate, generous wall-clock backstop (for example 10 times the CPU budget, and at least several minutes) catches a real hang. Its refusal names it as a hang backstop, distinct from the work budget.
- Refusal messages name which limit tripped (CPU work budget or wall backstop) and the measured values.
- Keep the Python and Rust editions behaviourally equal. Audit every "budget" and "fixed wall allowance" site in py/wrkslots and rs/wrkslotsd, and convert each one that bounds work, not waiting.
- Tests prove the CPU budget with a deterministic fake clock or an injected CPU-time source. No test depends on real wall time.

# Acceptance Criteria

- Test: with a fake CPU clock that stays under budget while a fake wall clock passes the old wall budget, remove and the census complete. With the fake CPU clock over budget, they refuse, naming the CPU budget.
- Test: a fake wall clock past the backstop refuses, naming the hang backstop.
- The three tests named above pass under a hot host in the gate, and an audit table of every converted site is in the resolution.

# Notes

Related: #1765 (load-sensitive gate tests, step 1 quarantine). Raised by a consumer team's lead on 2026-11-24, who pointed at the hot-machine rule.

## Resolution

Remove and cache-census work budgets now count CPU time (own CPU plus live-sampled and reaped children) at the same nominal limits, with a separate wall-clock hang backstop of 10x, at least 300 seconds. Refusals name the tripped limit (CPU work budget or wall-clock hang backstop) with measured CPU/wall values, in the strings sent to lead-014; no persisted field was added or renamed. Landed on github/main as 8f3816958b84db9d79e1850fb6dc71d59ebabcaf (gated head 860ead61, replay base d85452ab; full gate green on every wrkslots step, exclusive rerun green on the three unrelated steps).

Resolution audit (converted = CPU work budget at the same nominal limit plus a wall hang backstop of 10x, at least 300 seconds; refusals name the tripped limit with measured CPU/wall values; no persisted field added or renamed):

- Converted: remove-agent-batch per-item budget (`_ItemDeadline`, 60 seconds plus salvage scaling) including the /proc scan after the path fence; cache-census binding/traversal/root-validation/nested-Git/finalization budget (5 seconds); cache-glob planning budget and audit planning total; nested-Git judgment budget (120 seconds per command, 900 total). Python (`py/wrkslots/cli.py`) and Rust (`rs/wrkslotsd/src/audit_state.rs`) mirror each other. A running child's CPU is sampled live from `/proc/<pid>/stat`; reaped children count through the process CPU total.
- Already CPU: the standalone /proc scan bound (thread CPU with a wall multiple); kept, with hang wording aligned.
- Kept on wall time (waiting, not work): registry-lock waits, live-holder exit waits and evidence freshness, credential pacing, remote list/fetch and proof ages, Eden daemon and sandbox manager waits, short terminate/reap probes, and all byte/count/observation limits (already load-invariant). The validate-remove census operation bound stays on wall time: it bounds privileged helper processes and the seal window, whose finiteness is intentional.
- Follow-ups (still wall-bounded work, deliberately left for a separate change): the reclaimable-output walk (20 seconds), the retained-handle census (30 seconds), unit-resolution judgments (20 seconds), and operator `--scan-timeout` / `--census-seconds` bounds.

Deterministic proof: `py/wrkslots/tests/test_cpu_time_budgets.py` injects CPU and wall clocks (under-budget completion with wall past the old budget, CPU refusal, backstop refusal, census completion), plus `census_budget_tests` in the Rust edition. The three named hot-host tests pass focused; full gating evidence is recorded with the landing.

Related closures: this change closes the budget cause of #2459 (the remove-agent-batch per-item wall-clock budget, including ordinary remove as a batch of one); un-quarantining its two shared-submodule cases still needs their namespaced gate run. It does not by itself close a host-census wall bound kept on wall time above (see the validate-remove census entry); #2499 should be checked against that kept bound before closing.
