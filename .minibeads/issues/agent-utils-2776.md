---
title: 'agent-teams-parts-lock-files-parallel-flake: agent-teams parts test lock_files_never_outlive_their_assembly fails only under parallel load'
status: open
priority: 3
issue_type: bug
labels:
- agent-teams
- tests
- flake-triage
created_at: 2026-12-04T03:09:00-05:00
updated_at: 2026-12-04T03:09:00-05:00
---

# Description

`relay::parts::tests::lock_files_never_outlive_their_assembly` in `rs/agent-teams/src/relay/parts.rs` failed only under parallel load, and passes alone. Seen in #2769's runs on 2026-12-04; #2769's review found that change could not cause it. The parts tests drive `progress` and `deliver_due_assemblies` off `now_unix_ms()`, the wall clock, so how long a run takes can change what is due (owner rule 346 class: a wall clock in a test).

# Design

- First a pre-fix check: confirm the red is not from #2769's own change.
- Reproduce under a CPU quota in a scratch scope.
- Give the parts code an injectable clock (or have the test pass its own time), so the test decides what is due. No wall-clock dependence; the assertions stay unchanged. Share the seam with #2777.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- A red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage from the review of #2769 (its "Flakes" paragraph). Flake rule: a red is real until it is shown red under load and explained; passing alone does not clear it. Related: owner rule 346.
