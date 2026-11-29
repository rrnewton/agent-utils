---
title: 'right-thread-loses-place-on-left-scroll: with two columns and a thread open on the right, scrolling the left list during a search sends the right thread to its top when the search clears'
status: open
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

Two columns (1920x1080), a thread open on the right, read mid-thread. The reader searches, scrolls the LEFT list during the search, then clears. The right thread jumps to its top and loses the reader's place. It reproduces on main 458854c6 too, so it predates R4.

R4's walk (`open-thread` scene) avoids the left-list scroll on purpose for this reason: `click_card`'s docstring says a left-list scroll during a search loses the right column's place.

# Design

Find which hold or placement moves the right column on the clear after a left-list scroll. Likely candidates: a filter hold or walk-back scoped to the wrong column, or the clear's placement run with `inColumn` reading the wrong list. Then keep the right column's place through the search and the clear, whatever the left list does.

# Acceptance Criteria

- With two columns and a thread read mid-thread on the right, a left-list scroll during a search and the clear leave the right thread within 0.5 px (rule 370). A walk checks it (the `open-thread` scene with a left scroll, or a new scene), and it fails on main.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It came from R4's review b241, E (context), and was confirmed on main 458854c6.

Related: `#2426` (R4).
