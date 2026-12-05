---
title: 'vibe-talk-walk-back-step-pending-flake: after_a_drop_all_is_walked_back_to_its_start_from_the_copy_with_one_walk_at_a_time asserts no step back is pending, but a step waits only 1.5 s for the walk'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-30T15:15:00-05:00
updated_at: 2026-11-30T15:15:00-05:00
---

# Description

`tests/message_cache_serve.rs` `after_a_drop_all_is_walked_back_to_its_start_from_the_copy_with_one_walk_at_a_time` (`#2264`) walks Slack's All back to the channel's first message after a drop. At each step it asserts the step was not answered pending (line 5005):

    a fast walk left the step pending: {...}   (older_pending set)

A step back waits only `OLDER_WAIT` for the view's one re-list walk (`src/ops.rs`: `OLDER_WAIT = FIRST_PAINT_WAIT`, 1,500 ms of wall clock). Past that wait it answers `older_fallback` with `older_pending: true`, and the read runs on in the background. On a hot host, where the walk outruns 1.5 s, the step is pending and the test is red. Real time decides it, which owner rule 346 forbids in a gating check.

Seen by cl-loading on 2026-11-30 in full local runs of the parallel integration binary, about 1,500 tests (base 3aced6efe), while gathering `#2599`'s evidence:
- red in 2 of the 3 fixed runs (load1 226 and 271);
- not red in 2 control runs (load1 178 and 233);
- ok in each of the 14 most recent gates whose `vibe-talk.test.unit` log carries it.

Pre-fix check: `git log 3aced6efe..github/main` on `tests/message_cache_serve.rs`, `src/ops.rs`, `src/cache_first.rs` and `src/cache/sink.rs` lists nothing; main has not moved past the runs' base. `#2598` is the same file's older-step family, with the other side of the same timing: a first step that gets rows where it expected a pending answer.

# Design

Make the step's outcome a condition the test waits for, not a race against `OLDER_WAIT`. Either:
- accept a pending step as one the walk will answer: on `older_pending`, wait for the stream's `older` event (or poll the same cursor until it answers rows), then go on; and assert the invariant the test is about (every step answered from the copy, never by the provider's own walk, one walk at a time), not the latency; or
- run the step back with an injectable wait that the test holds open until the walk lands, as `#2599` did for the glossary budget.

Look at `#2598` alongside: both cases encode which side of `OLDER_WAIT` a step lands on.

# Acceptance Criteria

- The test passes in 10 full runs of the parallel integration binary on a loaded host (load1 recorded, above 200), and in its gate.
- A negative proves it still checks what it is for: a step answered by the provider's own walk (or two walks at once) still fails it.
- No wall-clock wait decides the test's outcome.

# Notes

Number allocated by coordb on 2026-11-30. Filed by cl-loading, issue file only. The fix goes to cl-flaketriage's queue unless cl-loading takes it after `#2426` R5b.

Related: `#2598` (the older-step family in the same file), `#2264` (all-view older load), `#2599` (the same rule-346 pattern, fixed with an injectable budget).

[rhino-preview] Step 0 disable landed 2026-12-05 in cae9a40ca (gate pass on b5bca9b73, 256 steps): `after_a_drop_all_is_walked_back_to_its_start_from_the_copy_with_one_walk_at_a_time` now carries `#[ignore = "#2616: wall-clock verdict (1.5 s OLDER_WAIT step); re-enable when event-waited"]`. The test is disabled, not fixed: the acceptance criteria above still stand. Slice 2 converts it per the Design above (a pending step waits for the `older` event; the copy and one-walk invariants decide) and re-enables it with a mutation proof and a CPU-quota hot-host run. Lane mu-atonce.
