---
title: 'merge-queue-kept-stale-roots-donor-race: the merge-queue donor test cancels a stale root a donor had admitted, twice under load'
status: open
priority: 2
issue_type: bug
labels:
- merge-queue
- tests
- flake-triage
created_at: 2026-12-04T16:29:00-05:00
updated_at: 2026-12-04T16:29:00-05:00
---

# Description

`kept_stale_roots_keep_their_donor_jobs_and_decide_after_a_landing` (`rs/merge-queue/tests/cli_donor.rs`, from line 2596) panicked at `cli_donor.rs:2682` with "a stale root a donor had admitted was cancelled" in two gate runs:

- on e47014fd0, 2026-12-01 04:48Z, gate run 1796097778899142293-f0879aeb;
- on 0c0945162, 2026-12-04 20:23Z, gate run 1796413410187477951-58dad7e4.

The assertion allows a stale root's job to be cancelled only if its donor never admitted it before the base moved: attempts 0, or `admitted` not true. In both reds a job the donor had admitted was cancelled anyway. That is either a real ordering defect between donor admission and the stale-root cancel, or a race in how the test reads them.

# Design

- The lead reading: a donor-polling admission race against the base move. The test and its donor stand-in poll every 200 ms (`std::thread::sleep(Duration::from_millis(200))`, for example at line 2646). So on a loaded host the admission can land on either side of the base move, and the cancel decision can read a state the admission has already changed.
- Read the ordering in the merge queue: when a donor's admission is recorded relative to the stale-root decision, and whether the decision reads the admission under the same lock or snapshot. Either show the product cannot cancel an admitted job, and make the test wait on the admission event instead of polling, or name the defect and fix it.
- Owner rule 346 applies unless the code read shows a product defect: no wall-clock waits or polling budgets in the test's verdict.

# Acceptance Criteria

- The ordering read is in Notes with file:line: either the product never cancels an admitted job (and the test now waits on events), or the defect is named and fixed with a test that is red before the fix.
- The test holds under a CPU-quota scope (the team's recipe), with runs and load1 in Notes.
- No assertion is weakened.

# Notes

Filed 2026-12-04 by cl-flaketriage at coordb's request. P2, in the owner-rule-346 class unless the mechanism says otherwise (the liaison, 2026-12-04). Not part of the #2759 cluster. Related: closed #1016 merge-queue-stale-probe (a culprit-search probe cancelled as stale counted as inconclusive). Unstaffed.
