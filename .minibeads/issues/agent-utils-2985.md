---
title: 'vt-reader-huge-msg-scroll: start huge-message reads at the top and follow downward'
status: closed
priority: 1
issue_type: feature
assignee: vt-page
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-09T00:00:00-08:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner P0 (au030 package reader-huge-msg-scroll): "when I turn on the reader
and I click on a huge message, the scroll jumps to the middle of the huge
message rather than moving up to the top and following the part that's
actually being read."

Root cause: #2721 lands advances top-aligned, but followReading then centres
every target in the middle-third band; centring a taller-than-port row lands
on its middle, and varying sentence heights can move the list back up.

Fix: tallFollowDelta/inTallPort — a target in a row taller than the port
aligns to the head of the visible area (floating clearance included), is left
alone while wholly in it, lands a quarter down when it exits the foot, and
never deltas negative for a long sentence already on screen. Fitting rows
keep middle-third centring. The jump-to-reading chip lands tall rows on the
lit sentence by the same rule. Browser walk registered as
vibe-talk.check.read-huge-follow-browser (209).

# Notes

## Resolution (2026-12-17 reconciliation)

Shipped in `87031d2196` after the red walk in `d92604811d`, and still
current in `followscroll.ts`: a target in a row taller than the port aligns
to the head of the visible area, is left alone while wholly in it, lands a
quarter down when it exits the foot, and never moves the list back up.
Fitting rows keep middle-third centring, and the jump-to-reading chip
follows the same rule.
