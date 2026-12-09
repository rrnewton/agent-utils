---
title: 'vibe-talk-at-once-tests-parallel-load: three cache-serve at-once tests red under full parallel debug load on wall-clock budgets and event ordering'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
created_at: 2026-12-09T17:00:00Z
updated_at: 2026-12-09T17:00:00Z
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
