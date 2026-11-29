---
title: 'search-unmatched-count-spans-cards: the hidden run''s "N unmatched messages" line counts across placed far cards and island seams, so after a growth it says 60 where 10 are between'
status: open
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

During a search with far cards standing (`#2426` R4), the line between shown rows that names a hidden stretch ("… 60 unmatched messages …") counts across placed far cards and across an island's "Messages not loaded" seams.
- Cause: `searchrows.ts` `seamsFor()` feeds `seamPlan` (present/rows/seams.ts) message rows only. It leaves out placed cards (`data-card`, `data-server-hit`, `#1786`) and never sees an island's gap seams (`li[data-island-gap]`) or a card's hit seam (`data-hit-seam`). So nothing ends a hidden run, and its count runs from one shown row to the next across them.
- Seen: after growing far hit 580, the hidden run after it joins 581-590 with the newest window's hidden rows. The matrix showed "… 60 unmatched messages …" between 580 and 600, where 10 stand between them. That is a wrong count on screen, the owner's 400 class.
- Also: after a growth, switching to a filter the grown hit fails (for example Links, then Mine) leaves the island's two "Messages not loaded" seams standing one above the other, with nothing visible between them (`#2507`'s matrix, `after-*-mine` cells).

# Design

- In `seamPlan`, a standing placed card, an island gap seam or a card's hit seam is a barrier. It ends the hidden run before it and counts nothing itself. The run's line stands next to the shown row on its own side, never across the barrier.
- Two seams with nothing visible between them collapse into one. The one that stays is the one a tap fills toward the reader (its key kept, so the fill still works). The other is hidden by a mark, not removed: islandview owns its nodes.

# Acceptance Criteria

- After growing a far hit, the line next to it counts only the hidden messages between it and the next shown row or barrier (10, not 60, in the 580 case). A walk checks it, and it fails on main.
- Adjacent "Messages not loaded" seams with nothing visible between them collapse into ONE seam, in EVERY filter combination: Links, the author filter (Mine/Theirs), Labels and Whose. A matrix cell shows it, and a negative fails on the `#2507` tree (liaison 1222).
- No rule-370 move: a row being read moves at most 0.5 px through the collapse.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review 2c99, item 9, carried over from F3 and not addressed in the dispositions.

The liaison's acceptance criterion for the double seams (1222, relayed by coordb 2026-11-28 ~7:55 PM ET) is in the Acceptance Criteria above. coordb: this is cl-loading's next item after `#2547`. `#2548` (a tall-card phone-author top-edge scene) may be folded into this walk work.

Related: `#2426` (R4), `#2507`, `#2548`.
