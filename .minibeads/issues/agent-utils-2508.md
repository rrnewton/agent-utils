---
title: 'label-clear-found-row-untested: a Labels clear now keeps #2423 found row as Escape does, for every label filter, and no walk covers a label clear over loaded rows'
status: open
priority: 3
issue_type: task
assignee: cl-loading
labels:
- vibe-talk
- tests
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

Since R4, `clearing = true` brings `#2423`'s found-row semantics to every label clear, not only to far cards (main.js, filterplace.ts). `clearing` only computes `measureFound`, so a label clear places `found` with `room = true` (`holdRowAt`) where it used to place `filterAnchor()`.

Changes for label filters with no far card:
- A reader who scrolled within the label results keeps the selection, or else the row nearest the middle (before: filterAnchor kept the top row on screen).
- A reader at the foot of the label results no longer follows the newest line (`foundAnchor` has no newest branch). This matches `#2423`'s Escape.

Unchanged: a round trip with no scroll since filtering, and the walk-back paths. With Pinned, the clear folds a far card, then Pinned shows, and leaving Pinned comes back to that island; that is benign.

It is intended, but no walk covers a label clear over loaded rows.

# Design

Add a walk scene (R4's walk, or the Labels walk): a label filter over loaded rows, the reader scrolled within the results, then Labels -> All messages. Check the found row (the selection, else the middle row) is kept within 0.5 px, and the foot case does not follow the newest line.

# Acceptance Criteria

- The scene passes on main as it stands (the behaviour is intended) and records it.
- A negative (the old filterAnchor placement) fails it.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review b241, D (LOW; confirmed by reading; intended, but untested).

Related: `#2426` (R4), `#2423`.
