---
title: 'search-forced-close-folds: a search close forced by a jump (deep link, reply arrows, reply counts) folds the middle far card into an island the reader did not ask for'
status: open
priority: 3
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

`setSearchOpen(false)` passes `clearing`, and these callers use it before jumping elsewhere:
- navigation.ts (a deep link to a hidden row, two call sites);
- replyarrows.ts;
- replycounts.ts.

`#2423`'s found row is the middle card, so R4 folds it into an island (`foldReaderHits`). Then the jump moves the reader away. That leaves an island the reader did not ask for: the floor is lowered, and the older-pages cursor is reset to the island's seed. This was in R4's c0256cd9 too, not from a later delta.

# Design

Fold only on the reader's plain clear (Escape, X, the magnifier, an emptied field). For example, put a flag on `keepingFilterPlace` that the forced-close callers do not set.

# Acceptance Criteria

- A deep link, a reply arrow or a reply count that closes the search folds nothing. A walk or unit test checks it, and it fails on main.
- The plain clears still fold the reader's far card (R4's clear scene stays green).

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review f1ec, N5 (LOW; plausible).

Related: `#2426` (R4), `#2423`.
