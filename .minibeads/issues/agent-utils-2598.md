---
title: 'vibe-talk-older-step-pending-flake: older_steps_after_a_drop_start_one_walk_and_the_step_is_then_served_from_the_copy gets rows from the copy on its first step instead of a pending answer'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-30T13:34:00-05:00
updated_at: 2026-11-30T13:34:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The vibe-talk integration test `message_cache_serve::older_steps_after_a_drop_start_one_walk_and_the_step_is_then_served_from_the_copy` (added in f25f33aff for `#2264 vibe-talk-all-view-older-load-stuck`) failed once in `vibe-talk.test.unit` on 2026-11-30 at 11:31 AM ET. That was gate 1796054157394488256-ca8a1a8d on 700b816fa, a local-ci-hub change, so vibe-talk itself was untouched.

It panicked at `tests/message_cache_serve.rs:4677` (the same line on main at 489e31cf6), the first assert after the first older step, `assert!(texts(&first).is_empty(), "{first}")`. The answer body shows the step was served from the copy at once:
- rows "message 2", "message 3" and the thread reply "only reply";
- `has_more` true and a `next_before` cursor;
- no `older_pending` key at all.

The test expects the opposite. `dropped_after_full_history` serves the newest page (`reason=poll`), then calls `mark_suspect_reason(..., "fill_writes_no_rows")` so that no claim of the copy stands, then calls `settled`. So the first step must begin the view's one walk and answer pending, with no rows.

Likely race (not yet shown): the setup's `reason=poll` read sets off a listing that is still in flight when `mark_suspect_reason` runs, and it lands afterwards. Landing re-lists the stretch, and the copy can then prove the older step itself. `settled()` waits only for the shadow's counts (`shadow_settled`) and the writer's queue (`quiesce_blocking`); it does not wait for a listing in flight. In that run it was the only failure (3,607 cases, 3,599 passed, 1 failed).

# Design

- First show the race: hold the poll-set-off listing at the fake (as the test already holds `conversations.history` for the walk), release it after `mark_suspect_reason`, and show the first step is then served from the copy. If it does not reproduce that way, find what else re-establishes the claim before the first step.
- Fix by waiting on a condition, never a clock: the setup waits until no listing is in flight before it marks the copy suspect, or holds that listing at the fake until after the mark. If the product should not let a listing that started before a suspect mark restore a claim, that is the product fix, and the test pins it.
- If it cannot be made condition-based promptly, disable only this test with `#[ignore]`, naming this issue, and keep the issue open for its return.

# Acceptance Criteria

- A held-listing repro shows the cause (or rules it out and names the real one).
- The test passes repeatedly in the vibe-talk integration run: 25x unloaded, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- No verdict depends on a wall-clock window: the setup waits on a condition (no listing in flight, or a held listing released on cue).
- It still shows the `#2264` behaviour: one walk per view, repeats answered pending at once and beginning nothing, then the step served from the copy.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Evidence: the gate's `vibe-talk.test.unit` step log of gate 1796054157394488256-ca8a1a8d, kept by cl-flaketriage. Related: `#2264`, owner rule 346.
