---
title: 'test-fake-exe-etxtbsy: wrkslotsd audit and wrkviz summarize tests exec a fake executable while a concurrent fork holds its write fd'
status: open
priority: 2
issue_type: bug
labels:
- tests
- flake-triage
- wrkslots
- wrkviz
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

Two Rust tests went red in one full gate (no load figures recorded for that run) with "Text file busy (os error 26)" (ETXTBSY), and both pass solo on the change's tree and on main:

- wrkslotsd `audit_state.rs:2632`, `a_live_git_reading_just_under_the_allowance_lets_the_command_finish`: "cannot execute Git: Text file busy (os error 26)".
- wrkviz `summarize_core.rs:3108`, `claude_backend_receives_each_callers_own_schema`: "could not start claude backend: Text file busy (os error 26)".

Both write a fake executable and exec it while a fork happening at the same moment in the same test process (another test thread spawning a child) still holds the write fd open in the child until it execs. Same class as #1114 and #1471. Under the hot-machine rule (owner, 2026-11-10: gating checks must be robust above 75% CPU), these are load-sensitive and must be fixed, not retried.

# Design

Use #1471's pattern in each helper that writes a fake executable and then runs it: write to a temporary name in the same directory, fsync, close, set the mode, rename into place, then exec. Alternatively open the write fd with O_CLOEXEC and, if exec still returns ETXTBSY, retry while a condition holds (bounded by attempts, never a sleep budget).

Grep the repository for every other "write a fake executable then exec it" helper (Rust test support, Python test fixtures, shell stand-ins: writers of a script followed by set_permissions/chmod and Command::new or subprocess on the same path) and move them to one shared helper where practical.

# Acceptance Criteria

- Both named tests use the write-close-rename (or O_CLOEXEC plus a conditioned retry) helper.
- A test that reproduces the race deterministically (for example a child held between fork and exec with the write fd inherited) fails on the old helper and passes on the new one, with no sleeps or wall-clock budgets.
- The issue's Notes list every other fake-executable writer the grep found, each fixed or explicitly out of scope with the reason.
- Both tests pass under a CPU-quota scope that reproduces load (the team's CPUQuota repro recipe).

# Notes

Found by the liaison in gate log 1796376874783131336-87cc009b while attributing #2759's run-B reds (12-04): solo reruns of both steps passed on the fix tree 25801545d (246/0, 26/0) and on main 50c0fc2c2 (261/0, 26/0). Until this lands, a re-gate red on exactly this ETXTBSY signature in either test goes to the liaison for a STEP-WAIVER decision citing this issue; any other red is real.
