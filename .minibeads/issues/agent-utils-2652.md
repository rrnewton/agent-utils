---
title: 'dagrun-test-reds-after-2170: rust.dagrun.test went red on two different dagrun tests on unrelated trees after #2170 closed'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- dagrun
- tests
- flake-triage
created_at: 2026-12-01T00:20:00-05:00
updated_at: 2026-12-01T00:20:00-05:00
---

# Description

`rust.dagrun.test` was listed known-red under #2170 (the nextest_outer 2 s bound). #2170 is closed (4dbf61560, 2026-11-24), and none of the step's later reds has that form. They are separate single-test failures:

- `tests/resource_caps_shared.rs` `two_processes_collide_without_the_fix_and_wait_with_it`: "the collision was not observed and handled" (about line 215), on the gate of 311a1f05 (2026-11-30 9:41 PM ET).
- `src/scheduler.rs` `a_dead_cpu_budget_monitor_says_the_budget_is_no_longer_enforced`: "a dead monitor must be audible exactly once; warnings were []" (about line 10668), on the gate of ee68002b (2026-11-29 4:22 PM ET).

A third form, proccpu's `Unavailable("malformed stat")`, is #1595's (noted there).

Pre-fix check: neither test file, nor dagrun's sources, changed on main after those heads. Both reds are on trees that do not touch dagrun.

The #2536 known-red migration drops this step's entry, so these reds are no longer labelled known-red.

# Design

- For each test: run it alone and in the full dagrun suite on current main, unloaded and under a CPU quota, to see whether it depends on timing (the collision test needs two processes to meet; the monitor test needs one warning from a dead monitor).
- Name the cause before a fix. Tests wait on conditions, with wall-clock bounds only as hang backstops (owner rule 346).

# Acceptance Criteria

- Each test either is shown robust under load (runs and load1 in Notes) or has its cause named and fixed with a red-first reproduction.
- Neither test's verdict depends on a short wall-clock window.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Evidence: the two gates' `rust.dagrun.test` step logs. Related: #2170, #1595, #2536.

[galaxy mu-shadow] 2026-12-18 audit: Both Rust tests still need load reproduction before a cause can be named; no light code slice is honest here.
