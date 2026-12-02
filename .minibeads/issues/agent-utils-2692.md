---
title: 'vibe-talk-offline-cache-room-wall-clock: the offline-cache walk gives the room under the composer 30 s of wall clock to catch up with the chip row'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T13:14:00-05:00
updated_at: 2026-12-01T21:18:00-05:00
---

# Description

Owner rule 346: no wall-clock budget decides a gating verdict. `vibe-talk/tests/offline_cache_browser.py`'s `wait_room` polls `ROOM_SETTLED_JS` for at most `STATE_S` (30 s) of wall clock, then judges once: "the room under the composer never caught up with the chip row". On a hot host that budget is a verdict.

Sightings: the phone walk, noted in #2404's Notes (2026-11-27, "noted, not filed"); the desk walk (`vibe-talk.check.offline-cache-desk-browser`) on 2026-12-01, on a gate of a head that does not change that walk or the helpers it uses (#2540's head; it reached `wait_room` through `park_still(40)`).

# Design

- `wait_room` (and its callers `park_still` and the jump waits beside it, which share `STATE_S`) wait on the condition itself under the hang backstop (`browser_waits.HANG_BACKSTOP_MS`), without a wall-clock budget; the failure keeps naming the state it stuck in.
- If the room never catches up because the page stopped drawing, the backstop still fails it by name.

# Acceptance Criteria

- No wall-clock budget is left in the offline-cache walk's settle waits; each waits on its condition under the hang backstop.
- The desk and phone walks pass repeatedly with the host above 75% CPU (runs and load1 in Notes).

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Related: #2404, #2540, owner rule 346.

2026-12-01 (cl-flaketriage): design settled from the code. `STATE_S` (30 s) bounds every condition poll in the offline-cache walk (45 waits: the jump offer, the room under the composer, parking, geometry settles, cache and service-worker state, and more); each polls the condition and fails by name when the bound runs out, and none expects the bound to run out (checked: every loop is followed by a check of its condition). So the fix is to make that bound the shared hang backstop (`browser_waits.HANG_BACKSTOP_MS`, 120 s) instead of a 30 s budget: a pass still takes as long as the page does, and only a wedged page fails, by the same named message. Other walks keep their own 30 s `STATE_S` (collapse_anchor_browser.py, empty_messages_browser.py); they are left for their own sightings.
