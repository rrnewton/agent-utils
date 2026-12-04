---
title: 'agent-teams-parts-unverified-success-parallel-flake: agent-teams parts test unverified_success_resets_the_attempt_counter fails only under parallel load'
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

`relay::parts::tests::unverified_success_resets_the_attempt_counter` in `rs/agent-teams/src/relay/parts.rs` failed only under parallel load, and passes alone, also on the change's base. Seen in #2769's runs on 2026-12-04; #2769's review found that change could not cause it. It belongs to the same `now_unix_ms()` class as #2776: the parts tests drive their timing off the wall clock.

# Design

- First a pre-fix check: confirm the red is not from #2769's own change.
- Reproduce under a CPU quota in a scratch scope.
- Fix through the same injectable-clock seam as #2776, so the test's timing is its own. The assertions stay unchanged.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- A red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage from the review of #2769 (its "Flakes" paragraph). Flake rule: a red is real until it is shown red under load and explained; passing alone does not clear it. Related: owner rule 346.
