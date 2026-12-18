---
title: 'dagrun-wall-clock-comparisons: two gating tests assert on wall-clock durations'
status: open
priority: 2
issue_type: bug
labels:
- dagrun
- tests
- flake-triage
created_at: 2026-11-29T10:03:38-05:00
updated_at: 2026-11-29T10:03:38-05:00
---

# Description

[mu-rustflakes] Owner rule 346: no gating check may depend on wall-clock timing; every gating check must pass on a hot machine with no wall-clock budgets. Two dagrun gating tests compare measured wall time against a fixed bound or an exact equality, and both went red on loaded gates on 2026-11-29:

- `py/tests/test_artifact_ready.py::test_dependent_releases_at_signal_while_producer_keeps_running` asserts the dependent started more than 1.5 s and less than 4.0 s after the producer started (`assert 1.5 < _stamp(tmp_path, "d_start") - p < 4.0`, from `date +%s.%N` stamps written by shell steps). On a gate with three concurrent gates running it measured 5.07 s and failed the `< 4.0` bound. The behaviour under test is that the dependent releases at the producer's ready signal while the producer keeps running; the lower bound and the companion ordering assertions (`d_end < p_end`, `c_start >= p_end - 0.05`) already name that, and only the 4.0 s upper bound is a host-scheduling verdict.
- `py/tests/test_cli.py::test_delegated_nested_run_keeps_descendants_in_outer_owned_subtree` (assertion at line 618) asserts the journal's timeout record carries `measured_s` exactly equal to `wall_elapsed_s` (`assert float(breach["measured_s"]) == float(breach["wall_elapsed_s"])`). On a loaded gate the two readings differed in the last millisecond (10.045 vs 10.046 s) and the exact equality failed; the same run's fixture output also carried `died after retiring, before publishing`. The behaviour under test is that one wall-timeout record exists for the outer step, names the step and its limit, and that the delegated descendants stayed in the outer-owned subtree; the two clocks were never the same reading, so exact equality asserts the host's timer resolution, not the product.

Unassigned.

# Design

- Wait on conditions with generous hang backstops; no verdict may come from a fixed wall-clock budget.
- For the artifact-ready test: keep the release ordering (dependent starts after the signal and before the producer ends; control starts at or after the producer ends), and drop or widen the 4.0 s upper bound into a hang backstop that only reports a stuck run (for example, the run completing at all, behind the harness's existing generous timeout), so a slow host cannot fail a run that released in the right order. Keep a lower bound only if it names a product guarantee (release not before the signal), expressed from the signal's own marker rather than elapsed seconds where the fixture allows.
- For the nested-run test: compare the two clock readings with a tolerance, or drop the equality and assert each reading independently against the recorded limit (`measured_s >= limit_s` already asserted; `wall_elapsed_s` likewise at or above the limit, within a stated tolerance for timer resolution). Keep the single-breach, unit, limit, and subtree assertions unchanged.
- If either test cannot be made condition-based promptly, disable only that test through the selection the gate already honours, naming this issue, and keep this issue open for its return.

# Acceptance Criteria

- Both tests pass repeatedly under load (host load1 at or above 75% of hardware threads, three concurrent gates) with the run count and load recorded in Notes.
- Neither test's verdict is decided by a fixed wall-clock bound or an exact clock equality; remaining durations are hang backstops only.
- The behaviours named above (release at signal with ordering intact; one timeout record naming step and limit, descendants in the outer-owned subtree) stay asserted.

# Notes

Filed 2026-11-29 at the lead coordinator's request, from two gate failures that morning (about 9:19 AM and 9:42 AM ET). Related: #1765 (the same rule applied to other load-sensitive gate tests).

[spacecraft-preview] 2026-12-12: condition-based fix prepared in both editions (producer waits for the dependent's end marker; ordering only) and the nested clock readings are judged independently against the limit. Python artifact 5/5 at CPUQuota=25%, nested test passes, Rust mirror formatted but not built while the sole broad gate owns disk/load. Host load was about 27 of 316 threads, so the repeated-above-75% clause remains for a coordinator-sequenced gate; this issue stays open.

[galaxy mu-shadow] 2026-12-18 audit: Same state as #2517: ordering fixes landed, load evidence remains.
