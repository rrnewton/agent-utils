---
title: 'vibe-talk-live-fed-refresh-behind-wall-clock: the live-fed side read test bounds its answer and the refresh behind it by wall clock'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

`message_cache_serve::a_live_fed_side_read_past_the_interval_is_answered_at_once_and_refreshes_behind` (`vibe-talk/tests/message_cache_serve.rs`, from line 2441) asserts that the side read answers within `AT_ONCE` (1 s). It then waits up to `WAIT` (20 s, through `tokio::time::timeout`) for `conversations.history` to be called behind the answer. It went red in the re-gate of #2759's change (gate 1796407065857986134-8c5fd36f), panicking at line 2468: "an upstream read of the list began behind the answer: Elapsed(())". That is the same owner-rule-346 family as #2286, #2598 and #2616: a wall-clock budget decides the verdict, and on a hot host it can run out before the behaviour under test happens.

A refresh behind the answer that never starts would also be a real defect: the page would keep serving a stale list. So the red must not be called "only the wait" until the code path is read.

# Design

- Replace the wall-clock waits with waits on the event itself. The refresh behind the answer is observed when it starts, through a seam or notification the cache already has or gains for tests, and the answer's "at once" is shown by its order against that refresh, not by elapsed time. Keep a generous hang backstop that only reports a hang and never decides the verdict.
- Read the code for a lost refresh behind: the deduplication and coalescing of the refresh against the test's second side read, and the bookkeeping that ages the upstream reads. Either show the refresh always starts, with file:line, or name the defect and fix it.
- Run the test under a CPU-quota scope (the team's recipe) on main and on the fix, and record the result.

# Acceptance Criteria

- The test waits on the refresh event, with no wall-clock budget deciding its verdict (owner rule 346).
- The code read is in Notes with file:line: the refresh behind always starts, or the defect is named and fixed with a test that is red before the fix.
- The CPU-quota repro result (main and fix) is in Notes, with runs and load1.

# Notes

Seen 2026-12-04 in the re-gate of #2759's change. P1 with this scope on the liaison's ruling (2026-12-04). Related: #2286, #2598, #2616, #2795, #2528. Filed by cl-flaketriage at coordb's request. Unstaffed.

[rhino-preview] Step 0 disable landed 2026-12-05 in cae9a40ca (gate pass on b5bca9b73, 256 steps): `a_live_fed_side_read_past_the_interval_is_answered_at_once_and_refreshes_behind` now carries `#[ignore = "#2794: wall-clock verdict (elapsed < 1 s, 20 s poll); re-enable when event-waited"]`. The test is disabled, not fixed: the acceptance criteria above still stand. Slice 1 converts or disables every other wall-clock verdict in `message_cache_serve.rs`; Slice 2 converts this test to wait on the refresh event and re-enables it with a mutation proof and a CPU-quota hot-host run. Lane mu-atonce.
