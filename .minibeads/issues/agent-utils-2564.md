---
title: 'read-start-follow-half-pixel-margin: the read start walk''s phone reader moves the reader''s row exactly 0.5 px, its limit, in every run, and its desk walk went red at 0.8 px twice on gates'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- hot-host
created_at: 2026-11-29T10:17:00-05:00
updated_at: 2026-11-29T13:21:00-05:00
---

# Description

vibe-talk.check.read-start-follow-browser (`vibe-talk/tests/read_start_follow_browser.py`) checks rule 370 after the reader's own scroll: over the 240 frames after a read starts, the row the reader was looking at stays within 0.5 px.

It passes by its boundary:
- In 12 focused runs on each of two trees, the phone walk (phone-light-reader) moved the reader's row exactly 0.5 px in every run on both. A move of 0.5 px passes; the next half pixel fails.
- On 2026-11-29 the desk walk went red twice, on gates whose heads touched no page code, both based on 26eb1b25: "desk-light: the row the reader was looking at (508) moved 0.8 px after the start (limit 0.5)" (frames f21, then f1; playing True). In the same 24 focused runs the desk walks stayed at 0.0-0.2 px.

Neither the half-pixel move nor the desk's 0.8 px has a named cause.

# Design

- First name the move: trace the frame where the phone row moves, and what changes in it (the Reading chip, a redraw, the scroll snapping to device pixels, a font or image settling).
- Then either remove the move (the reader's own scroll should leave the row where it stood), or, if it is the browser's sub-pixel rounding, bring numbers on the whole-pixel question: what the device-pixel grid allows at each profile's device scale factor, and whether the limit should be stated in device pixels.
- The limit is not loosened without those numbers and the liaison's OK.
- Never a waiver line: a red of this step is not waived while this is open.

# Acceptance Criteria

- The cause of the phone walk's 0.5 px move is named, with the frame and the change that moves the row.
- Either the move is gone (phone-light-reader at 0.0 px over N runs at CPUQuota 25%, with load1 recorded), or the limit is restated in device pixels with numbers per profile and the liaison's OK.
- The desk walk's 0.8 px red is reproduced or explained.
- No waiver line names vibe-talk.check.read-start-follow-browser while this is open.

# Notes

Filed by cl-flaketriage at coordb's request, 2026-11-29; the number is coordb's. Owner: cl-flaketriage, after `#2545`.

The counts, 2026-11-29 9:51-9:58 AM ET, load1 181-210, all 12 runs rc 0 with 5 of 5 walks. Each run lists [desk-light-reader, desk-light-key, phone-light-reader] in px:
- main 26eb1b25: runs 1-4 [0.0, 0.0, 0.5], run 5 [0.2, 0.0, 0.5], at CPUQuota 25% [0.0, 0.2, 0.5];
- its parent c74d50c3: runs 1-5 [0.0, 0.0, 0.5], at CPUQuota 25% [0.2, 0.0, 0.5].

The two gate reds were on heads 63c7ef3d1 (8:53 AM ET, frame f21) and 6931b0878 (9:19 AM ET, frame f1). The step had never been red in the gate ledger before.

`#2495` (the selection chip strip, 26eb1b25) is cleared: main and its parent agree run for run.

Related: `#2527` (the read's start watch), rule 370.

The cause, measured 2026-11-29 on main d7085dc4 with the walk's frame trace extended (each frame's scrollTop, the list box, the log's offset, the row's place in the content, and the heights above it):
- Phone, 15 of 15 runs identical. When the finished read archives its row (row 500, above the reader's row), the row's Done button becomes Unarchive: 49.2 -> 78.1 px. Its controls box (Reply 51.0 + more 29.8 + Done or Unarchive, 8 px gaps) needs 174.9 px instead of 146.0 px. On the 301.2 px header line at 390 px, beside the author (52.7 px) and the time (83.2 px), it no longer fits and wraps to a second line: the header grows 20.484 px.
- The keeper takes that back by scrolling a whole 20 px; at devicePixelRatio 1 the scroll position is a whole number. Every run: row +0.484 = scroll -20.000 + content above +20.484, with the list box and the log's offset unmoved. The walk printed it as "0.5".
- A first reading blamed the reading mark leaving the author name. That was wrong: "reading" (47.6 px) to the name (52.7 px) alone still fits; the Done -> Unarchive label tips it.
- Desk: when a slow start lands inside the window (at CPUQuota 25%, 11 of 26 walks; unloaded 0 of 10), the read row's clamped body opens (61.219 -> 102.031 px, +40.812), the keeper scrolls +41, and 0.188 px is left. The liaison counts it legitimate.
- One whole-pixel compensation leaves the change's distance to a whole pixel, at most 0.5 px (round to nearest, as observed: 20.484 -> 20, 40.812 -> 41). `#2527` had already accepted the phone's fixed 0.5 px sub-pixel offset.

The liaison's decision (review 1273): no change to the header. The rewrap is an ordinary content change on archive that the keeper compensates within the single-compensation bound, deterministic and not a flake risk. The walk now prints the row move to three decimals, with the 0.5 px limit unchanged, so 0.484 px is not misread as "at the limit".

If the owner ever asks about the header growing on archive, the options measured were:
- (a1) the Done/Unarchive control keeps the wider label's width in both states, so the header never rewraps on archive; a phone header that fits one line only with Done would then be two lines from the start;
- (a2) a narrow-screen Unarchive label no wider than Done (wording, or an icon with its accessible label kept);
- (a3) the author's name gives way (flex-basis 0, with a minimum width) before the controls wrap, so the name ellipsizes a little more once archived.

Still open: the desk walk's 0.8 px gate reds, above the single-compensation bound. That means either two compensations in one window, which would bring a restated limit with numbers, or a compensation against a stale height, which would be a keeper bug to fix red-then-green. Not reproduced in 36 desk walks on main so far.

## Resolution

Both moves are named; the one above the single-compensation bound is fixed and live.

- Phone, 0.484 px: the finished read archives its row. Done becomes Unarchive, the header rewraps (+20.484 px above the reader's row), and the keeper scrolls a whole 20 px back at devicePixelRatio 1. The liaison's review 1273 kept it, as deterministic and within the bound. The read start walk now prints the move to three decimals, limit unchanged (094809e9, landed 2377cc5c).
- Desk, 0.8 px: caught with a write log at CPUQuota 10%. The hold asked the right place (758.8125) at the list's foot, but sized its room past the foot from the rounded scrollHeight, so the browser could reach only 758. On main, every logged hold that landed past the foot came up 0.8125 px short (2 of 46 holds). writeHold now sizes the room for the whole pixel the write lands on, plus one for the rounding (c0052d20, test 6e28c7e9). Live in 47a05777: deployed 2026-11-29 at 1:01:09 PM ET, with a clean 15-minute watch and the fix's strings in the release bundle.

The acceptance criteria:
- The phone move's cause is named: the frame where the read stops playing (f226-f230), and the archived row's header rewrap.
- The second criterion is superseded by the liaison's decision (review 1273). The move stays, at 0.484 px, under the unchanged 0.5 px limit, now printed exactly. No header change; options (a1)-(a3) are kept in the Notes.
- The desk 0.8 px is reproduced and explained. The new unit test fails on the old keeper (0.8125 px off) and passes. The fix's gate was green: 257 steps, none failed or incomplete. The desk key walk at CPUQuota 10%: 39 of 39 completed walks with no 0.8, against about 1 in 38 on main.
- No waiver line named vibe-talk.check.read-start-follow-browser while this was open.
