---
title: 'vibe-talk-quote-reply-dock-keeps-post-visible: the docked reply box must not cover the quoted post'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-22T11:05:00-05:00
updated_at: 2026-11-22T11:05:00-05:00
---

# Description

After #2063 the quoted post holds still when quote-reply opens, but the reply box docks at the foot of the column and covers the quoted post itself when the post sits low on screen, on phone and in the desktop two-column view. The owner cannot see the post they are replying to.

# Design

Cap the dock so the box sits no higher than the quoted post's last line: the quoted post stays fully visible and still, and the box overlaps only rows below it. If the post is too tall for both to fit, keep the post's last lines visible and say so in the test. Compose with #2063's stillness and #2076's top anchor in the same scroll owner.

# Acceptance Criteria

- Frame checks: the quoted post's top stays within 0.5 px, and its bottom is not covered by the box, phone 412 and desktop 1280, windowed on and off; screenshots of the low case on phone and desktop, light and dark.

# Notes

Owner request 297 follow-up; filed by the coordinator.

[watermelon-full-preview] Findings (mu-dockcap, 2026-11-22): measured on the
landed `#2063` tree with the quote-still fixture (a synthetic long message in
a thread, the real page): the foot-docked box's top stood 225 px (desktop
1280x800) and 248 px (phone 412x915) above the quoted post's bottom in the
low case, and 8-23 px above it mid-column, covering the post the reader is
answering. Fix: `dockReplyAtFoot`'s stand is capped at the quoted post's
bottom (`vibe-talk/web/src/view/channel/replysession.ts`) -- the box stands
no higher than the post's last line, overlaps only rows below it, and where
the post and the box are too tall for both (the low case) extends past the
column's foot rather than cover the post; the post's last lines stay
visible. No scroll is written, so `#2063`'s stillness and `#2076`'s top
anchor in the same scroll owner are untouched. `quote_still_browser` now
asserts, in every frame while the box is open, that its top stays at or
below the post's bottom (measured worst cover 0.3 px, rounding, against the
0.5 px bound; post top worst 0.0 px in all eight cases). The reply and
inline-reply walks' docked-at-the-foot assertions now accept the capped
stand below the answered row, and their low cases press the box's controls
without scrolling the list to them.
