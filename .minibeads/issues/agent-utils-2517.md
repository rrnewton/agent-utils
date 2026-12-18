---
title: 'dagrun-cli-wall-breach-clock-equality: a dagrun CLI test asserts two separately read clock values are equal to the millisecond'
status: open
priority: 3
issue_type: bug
labels:
- dagrun
- tests
- flake-triage
created_at: 2026-11-28T18:56:00-05:00
updated_at: 2026-11-28T18:56:00-05:00
---

# Description

`py/tests/test_cli.py::test_delegated_nested_run_keeps_descendants_in_outer_owned_subtree` checks the outer wall-timeout record. It asserts `float(breach["measured_s"]) == float(breach["wall_elapsed_s"])`.

The two values are read from the clock at slightly different moments and printed to the millisecond. On a busy host they can differ by one unit: on 2026-11-28 a run of the dagrun component tests failed with `assert 10.045 == 10.046`. The same test passed three times alone right after.

An exact equality between two clock readings is a wall-clock-sensitive assertion, which owner rule 346 keeps out of gating checks.

# Design

- Either make the record's two values come from one clock reading, so equality holds by construction, or compare them within a small stated tolerance (for example 0.01 s) with a comment saying why.
- Check the Rust engine's matching test, if one compares the same two fields, and apply the same rule.

# Acceptance Criteria

- The test no longer depends on two clock readings agreeing to the millisecond, and it passes on a host above 75% CPU.
- If the record changes so both values come from one reading, both engines change together, with a test in each.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned). Seen while validating #2514.

[spacecraft-preview] 2026-12-12: condition-based fix prepared in both editions (producer waits for the dependent's end marker; ordering only) and the nested clock readings are judged independently against the limit. Python artifact 5/5 at CPUQuota=25%, nested test passes, Rust mirror formatted but not built while the sole broad gate owns disk/load. Host load was about 27 of 316 threads, so the repeated-above-75% clause remains for a coordinator-sequenced gate; this issue stays open.

[galaxy mu-shadow] 2026-12-18 audit: The condition-based fix is on main; only the repeated above-75% load clause remains, and a light lane cannot claim it.
