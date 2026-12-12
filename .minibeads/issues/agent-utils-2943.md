---
title: 'tick-hub-python-suite-in-dag: run the edited Python tick-hub tests in a DAG node'
status: closed
priority: 2
issue_type: task
created_at: 2026-12-08T18:40:08+00:00
updated_at: 2026-12-08T18:40:08+00:00
---

# Description

The Python tick-hub edition was declared frozen and its test suite runs in no validation DAG node. It has since been edited for real consumers: literal braces in captured values, timeout partial evidence, and the partial line model. Each fix carried focused test runs by hand, but no gate executes those tests, so a later edit can break the Python path with every check green.

Either run the Python tick-hub tests for the edited surface in a DAG node, or stop editing the edition and move its consumers to Rust. The current state, edited but ungated, is the one to end. Related: #2937 tick-hub-placeholder-values-literal, #2938 tick-hub-timeout-partial-evidence, #2942 tick-hub-partial-line-model.

# Acceptance Criteria

- A DAG step runs the Python tick-hub engine and probes tests at least, and selection picks it up when the Python edition changes.
- A planted failure in a Python tick-hub test makes the step fail.
- The frozen-edition inventory and editions record say what now runs, instead of claiming the suite goes nowhere.

Verified on main: code landed in f3472e6cb; Rust tick-hub 109 tests, Python engine 53 and probes 10 pass.
