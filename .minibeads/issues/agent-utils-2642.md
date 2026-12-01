---
title: 'wrkslots-seal-phase-supervised-failure-escapes: a supervised mountinfo timeout in the validate seal phase becomes a named refusal, not an uncaught exception'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- wrkslots
created_at: 2026-11-30T22:38:00-05:00
updated_at: 2026-11-30T22:38:00-05:00
---

# Description

At 1% CPU (a test run starved with `systemd-run --user --scope -p CPUQuota=1%`), `test_b6_the_command_returns_within_its_bound_when_the_kill_step_hangs_unkillably` fails before its kill step. The seal phase's supervised mountinfo read (`_seal_validate_batch_targets` -> `_assert_proc_consistent` -> `read_self_mountinfo`) ran past its own bound, so its helper was abandoned and the supervise scope tainted. The next read raised `supervise.Tainted`, which left `main` as an uncaught exception instead of a named refusal.

Nothing had been deleted: the seal phase precedes the kill and the delete. The same failure happens on the slice before and after #2392's round-3 fixes, and only under starvation far beyond a hot host (3% CPU passes).

# Design

- Convert a `supervise.SupervisedFailure` (timeout, abandoned, tainted, incomplete) that escapes the seal phase into a named refusal: the step, the bound, and the abandoned helper's pid. The slot stays held, nothing is deleted, and recovery or a retry stays possible.
- Keep the rule that no mount call follows an abandoned helper in the same scope.

# Acceptance Criteria

- A test forces the seal-phase supervised read past its bound (a fake slow helper; no wall-clock assert) and checks a named refusal with a nonzero exit code, no traceback, nothing deleted, and the hold and journal intact.
- Rule 346: conditions plus hang backstops only.

# Notes

[opus 5] Filed 2026-11-30 by cl-census; coordb assigned the number. This is one of the two MUST3 starved-run follow-ups named in #2392's Notes. Related: #2392, #2643.
