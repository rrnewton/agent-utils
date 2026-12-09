---
title: 'vibe-talk-at-once-tests-parallel-load: three cache-serve at-once tests red under full parallel debug load on wall-clock budgets and event ordering'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
created_at: 2026-12-09T17:00:00Z
updated_at: 2026-12-09T17:43:33Z
closed_at: 2026-12-09T17:43:33Z
---

# Description

Three cache-serve timing tests red in full parallel debug integration runs (load1 24-46, 2026-12-09), including on a clean-main control, and green alone together in 0.14 s:

- `message_cache_serve::a_narrowed_step_back_answers_held_rows_at_once`: tokio timeout `AT_ONCE=1s` Elapsed while upstream held.
- `message_cache_serve::a_page_step_back_answers_pending_then_lands_and_backs_off_honestly`: failed-walk `LiveOlderEvent ok=true` where `!ok` asserted — a refresh/walk behind the partial answer can land before the failing walk.
- `cache_miss_at_once::a_forward_miss_claims_no_progress_and_publishes_the_change`.

Cause class: wall-clock budgets and event ordering under parallel debug load, the #2286 family. These are gating tests with real-time verdicts; owner rule 346 says such tests are disabled until robust, or made robust.

# Design

Fix by condition/event waits: a held upstream proves at-once without a 1 s verdict (answer recorded while the upstream is still held), and name the walk whose event is asserted so a background refresh landing first cannot satisfy or break the assertion. No elapsed-time verdicts. If a case cannot be made robust promptly, disable it with this issue as the tracker and bring it back when robust.

# Acceptance Criteria

- The three tests pass in repeated full parallel debug integration runs under load (N runs, 0 failures), or are disabled with this issue named at the disable site.
- No test verdict depends on elapsed wall-clock time.
- Solo runs stay green.

# Notes

Found during #2951 verification runs (five full parallel debug integration runs; reds also on the clean-main control, so not caused by the goto seed fix). Evidence: au030-to-449/2951-land logs (runs.txt, alone.txt) on the coordinator host.

Resolution (2026-12-09, this change): none of the three was a sleep to
lengthen. The narrowed step's cursor sat exactly at the coverage
claim's end, so the untagged step walked the provider inline and
passed only when a behind refresh stole its one-shot hold; it now
steps from inside the claim and asserts the dated partial only a
cache answer carries. The page test's failing walk never started —
a behind read held the backward claim, and writer lag could flip
the walk to `fetch_page`; the probe is held, the claim drained, the
writer quiesced, and the failing walk named by its own hold. The
forward miss's armed retry could beat the aged poll to the due
slot through a method the count never saw; the refresh is held by
method and age-and-poll repeats until a poll provably starts it.
Evidence on devbig030, load1 24-46: the three alone 10/10, ok in
5/5 full parallel debug integration runs (one run wholly green;
the others red only startup child-exit budgets, a separate class),
clippy and fmt clean, and publishing every older event ok=true
reds the page test. [spacecraft_v1_preview_int]
