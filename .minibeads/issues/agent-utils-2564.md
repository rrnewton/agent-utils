---
title: 'read-start-follow-half-pixel-margin: the read start walk''s phone reader moves the reader''s row exactly 0.5 px, its limit, in every run, and its desk walk went red at 0.8 px twice on gates'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- hot-host
created_at: 2026-11-29T10:17:00-05:00
updated_at: 2026-11-29T10:17:00-05:00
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
