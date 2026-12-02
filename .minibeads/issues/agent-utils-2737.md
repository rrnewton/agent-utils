---
title: 'testrun-core-proccpu-malformed-stat: proccpu live stall test panicked on Unavailable("malformed stat") (duplicate of #1595)'
status: closed
priority: 2
issue_type: bug
labels:
- testrun-core
- dagrun
- flake-triage
created_at: 2026-12-02T18:41:00-05:00
updated_at: 2026-12-02T18:41:00-05:00
closed_at: 2026-12-02T18:41:00-05:00
---

# Description

`proccpu::tests::an_off_cpu_stall_does_not_use_up_the_scan_budget` panicked at testrun-core/src/proccpu.rs:1432 with `called Result::unwrap() on an Err value: Unavailable("malformed stat")` in #2727's gate (head 8ba444ffd, 2026-12-02 about 6:28 PM ET, step rust.dagrun.test). The number was reserved for this sighting and is cited in a waiver.

# Design

None here: see #1595.

# Acceptance Criteria

- #1595's.

# Notes

## Resolution

Duplicate of #1595 proccpu-malformed-stat-skip, which already tracked "malformed stat" failing the whole CPU scan, with two earlier sightings. The cause found for this sighting is a task reaped while its stat was read, which the kernel prints with ppid, pgrp and session at 0, -1 and -1. It is recorded in #1595's Notes, and the fix lands under #1595. Closed in its favour.
