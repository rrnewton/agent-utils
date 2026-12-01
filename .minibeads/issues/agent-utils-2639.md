---
title: 'vibe-talk-scroll-stability-older-held-wallclock: the scroll-stability browser check fails when the older page is not asked for within 30 s of wall time'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-30T22:30:00-05:00
updated_at: 2026-12-01T02:40:00-05:00
---

# Description

Owner rule 346: no gating check may depend on wall-clock timing. `vibe-talk/tests/scroll_stability_browser.py` scrolls to the head of the long thread and then waits for the older-page request with `reader.check(api.older_held.wait(HOLD_LIMIT_S), "scrolled to the head of the long thread, no older page was asked for")` (about line 1093). `HOLD_LIMIT_S = 30.0` (about line 128). The 30 s of wall time decides the verdict: on a crowded host a page that is merely slow to ask reads as one that never asks.

Occurrence: the gate on 0450c1f98 (base 35cdda047, finished 2026-11-30 9:34 PM ET, three gate slots busy) failed only `vibe-talk.check.scroll-stability-browser`. Main passes the check alone 3/3. A SIGNATURE for it is on the known-red list meanwhile.

# Design

- Wait on the condition (the older-page request arriving) with only a hang backstop, about 600 s, and fail on expiry with what the page was doing.
- `HOLD_LIMIT_S` is also used by the hold's release wait (about line 348) and a deadline (about line 594). Check each: a bound that only frees a hung hold can stay a backstop, but none may decide a verdict.

# Acceptance Criteria

- No verdict of the scroll-stability check depends on a short wall-clock bound; the bounds that remain are hang backstops.
- The check passes repeatedly on a hot host (load1 >= 237, recorded per run in Notes) and alone.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Evidence: the gate's `vibe-talk.check.scroll-stability-browser` step log for the 0450c1f98 run. Related: owner rule 346.

## Resolution

Fixed in 3c0235220 (2026-12-01, cl-flaketriage), landed as 269858e91 replayed onto main; the changed file is identical to the gated one.

- Change, test-only: the walk's HOLD_LIMIT_S is the shared browser-walk hang backstop (browser_waits.HANG_BACKSTOP_MS, 120 s) instead of 30 s. It bounds the wait for the page to ask for the older page (the verdict wait that went red), the fake server's hold of that page, and the frame watch's wait for a drawn batch to settle; each returns as soon as its condition holds.
- Evidence, limited: the red did not reproduce alone. Main's walk passed alone 3/3 and under 1-CPU and 20% CPU quotas (2/2 each), and so did the change; the change passed 2/2 at load1 233-275. With the bound cut to 0.05 s the walk still passed alone (the page asks within milliseconds when uncontended), so no red-first exists without gate contention. Landed as rule-346 hygiene on review: a 30 s window decided a verdict.
- The contention cause, shared with the shots walks that time out only under concurrent gates, is #2655.
- Gate pass on 3c0235220: 253 steps, full selection, none failed, incomplete or known-red.
