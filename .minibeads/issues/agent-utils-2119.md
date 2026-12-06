---
title: 'vibe-talk-quote-reply-dock-keeps-post-visible: the docked reply box must not cover the quoted post'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-22T11:05:00-05:00
updated_at: 2026-12-06T14:06:59-05:00
---

# Description

After #2063 the quoted post holds still when quote-reply opens, but the reply box docks at the foot of the column and covers the quoted post itself when the post sits low on screen, on phone and in the desktop two-column view. The owner cannot see the post they are replying to.

# Design

Cap the dock so the box sits no higher than the quoted post's last line: the quoted post stays fully visible and still, and the box overlaps only rows below it. Where the room below the quoted post is smaller than the box, the box shrinks to that room (its writing area scrolls inside itself) instead of covering the post, down to a minimum box of its fixed parts plus three lines of writing area. If the post is too tall for both to fit even at that minimum, the list makes one move at the moment the reply opens, by exactly the shortfall, so the post's last lines stand above the box and stay there; the test names that one move and its size. Compose with #2063's stillness and #2076's top anchor in the same scroll owner. Plain replies keep their existing behaviour.

# Acceptance Criteria

- Frame checks counted per animation frame (60 frames after the box opens, 30 through Cancel): in every frame the box's top is at or below the quoted post's bottom (within 0.5 px), and the quoted post's top stays within 0.5 px — phone 412 and desktop 1280, windowed lists on and off, the post mid-column and low on screen. The tall case instead shows exactly one step of exactly the shortfall at open, the post's last lines above the box in every frame after, and no further movement.
- The box stays inside the column's band with its Send and Cancel controls hittable, and its writing area shows at least two full lines, in every case above, keyboard open and closed.
- The same checks fail on the page before this change in the low cases (the box covers the quoted post), and plain replies keep passing their existing box-clear checks.
- Screenshots of the low and tall cases on phone and desktop, light and dark, keyboard open and closed.

# Notes

Owner follow-up request (2026-11-21); raised to priority 0 on 2026-12-06 under the owner's rule that a direct owner UI request is P0. Related: #2063 (the quoted post stays still; this issue caps the dock that stillness introduced) and #2395 (plain Reply already keeps its box clear of the row it answers; quote-reply was left pixel-still there).
