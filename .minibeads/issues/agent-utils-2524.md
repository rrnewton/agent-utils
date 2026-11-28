---
title: 'merge-queue-adaptive-window-overlap-assertion: a merge-queue test requires two fake validations to have overlapped in time'
status: open
priority: 3
issue_type: bug
labels:
- merge-queue
- tests
- flake-triage
created_at: 2026-11-28T18:56:00-05:00
updated_at: 2026-11-28T18:56:00-05:00
---

# Description

`rs/merge-queue/tests/cli_run.rs::adaptive_window_grows_on_landings_and_halves_on_a_red_that_timed_out` ends with `assert!(r["max_concurrent"].as_u64().unwrap() >= 2)`. That asserts at least two of its fake validations actually ran at the same time.

Whether they overlap depends on scheduling. On a busy host the second can start only after the first has finished. On 2026-11-28 a full gate failed on exactly this assertion (host load about 266); the same tree passed on its solo rerun.

The window behaviour the test is named for (it grows on landings and halves after a red that timed out) is already asserted on the recorded `windows`. Requiring real overlap is a scheduling-sensitive assertion, which owner rule 346 keeps out of gating checks.

# Design

- Assert what the run decided, not what the host happened to schedule: for example, that the window allowed two or more validations at once (from `windows`, or from the number of validations started while another was open, if the report records it).
- Drop the observed `max_concurrent >= 2`, or make it deterministic: hold the first fake validation until the second has started.

# Acceptance Criteria

- The test passes on a host above 75% CPU without depending on two processes overlapping by chance.
- The window growth and halving it is named for stay asserted.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned). Seen in the #2514 gate (row 1795903679487515391-8eb5b34d).
