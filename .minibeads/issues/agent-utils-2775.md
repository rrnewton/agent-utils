---
title: 'agent-teams-health-pinned-designation-parallel-flake: agent-teams health test pinned_designation_is_flagged_for_queue_deliverers fails only under parallel full-suite load'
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

`health::tests::pinned_designation_is_flagged_for_queue_deliverers` in `rs/agent-teams/src/health.rs` failed only in parallel full-suite runs, and passes alone on both the change's base and the fixed tree. Seen in #2769's runs on 2026-12-04. #2769's review found that change could not cause it: a different test binary, and nothing it touches.

The test builds a pinned designation from its own process identity (`proof::identity_of(std::process::id())`) and expects the `pinned-designation` flag. Then it moves the recorded start time and expects `designation-not-live`. The suspected cause is that reading its own identity, or the liveness check behind the flag, depends on host load.

# Design

- First a pre-fix check: confirm the red is not from #2769's own change, and that main's code is the same.
- Reproduce under a CPU quota in a scratch scope, with this test alone and the suite in parallel.
- Name the mechanism from evidence (what the health evaluation reads and when), then fix the seam: a deterministic identity, or a condition wait under the hang backstop, so the test does not depend on host timing (owner rule 346). The assertions stay unchanged.

# Acceptance Criteria

- The pre-fix check is recorded in Notes.
- A red under a CPU quota on the current test, and green with the fix under the same quota, with the runs and load1 in Notes.
- No assertion is weakened.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage from the review of #2769 (its "Flakes" paragraph). Flake rule: a red is real until it is shown red under load and explained; passing alone does not clear it. Related: owner rule 346.
