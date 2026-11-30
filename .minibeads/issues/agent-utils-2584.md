---
title: 'search-seam-merge-unwalked: no walk asserts that two "Messages not loaded" seams with nothing loaded between them merge into one, in each filter, with a negative'
status: open
priority: 2
issue_type: task
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T21:14:00-05:00
updated_at: 2026-11-29T21:14:00-05:00
---

# Description

`#2502` (landed 2a2ba1ba, live) merges two "Messages not loaded" seams that stand with nothing loaded between them. searchrows.ts `collapseSeams` keeps the first, a live tap, and marks each next one `data-seam-merged`; the stylesheet (12-channel-rows.css) hides it (liaisons 1222, 1247). The seams it walks over are a far card's seam (`data-hit-seam`) and an island's gap seam (`data-island-gap`). A held row, shown or hidden, or a placed card between two seams keeps them apart.

Nothing tests that merge:
- No tests/js case mentions `data-seam-merged`.
- The R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`) reads the mark in one place only, `#2551`'s island-seam census.
- No scene builds such a pair and asserts that one seam stands. No negative fails on a page without the merge.

`#2502`'s evidence for its double-seam criterion was `#2507`'s cell, the one the liaison set (1248). There, 21 held messages lie between the two seams, and the page now says them: "Messages not loaded / … 21 unmatched messages … / Messages not loaded". The count invariant backed it. `#2502`'s Resolution records the merge itself as unverified.

Which pairs today's page builds during a search is not established. An island's gap seams stay hidden while a search is typed (liaison 1248) until `#2551`'s part b lets them stand. That is when an island's gap seam and a far card's seam can meet with nothing between them.

# Design

- Give the R4 walk a scene that puts two seams side by side with nothing loaded between them, in each filter: Links, the author filter (the Whose toggle: Mine, Theirs, Everyone) and Labels. A fixture shape may be needed, for example two far hits whose cards meet with no held row between them.
- In each state, read the seams that stand from the DOM (shown, not `search-hidden`, not merged). Assert that no two of them stand next to each other with nothing loaded between.
- Assert that the seam that stays is a live tap: a far card's seam grows its card, and repeated taps fill the stretch (liaison 1247). The reader's row moves at most 0.5 px through the merge and the tap (rule 370).
- Add a negative: a page variant with `collapseSeams` disabled (page_sources `variant()`) must fail the new check.
- If the pairs only meet once island seams stand during a search, this waits for `#2551`'s part b, or is built with it.

# Acceptance Criteria

- In each filter (Links; Mine, Theirs and Everyone on the Whose toggle; Labels), a walk scene builds two seams with nothing loaded between them and asserts that exactly one stands, on phone, desk and desk2.
- The seam that stands is a live tap, and the reader's row moves at most 0.5 px.
- A negative with the merge disabled fails the new check.
- Existing scenes and their checks are unchanged.

# Notes

Filed by cl-loading at coordb's request, 2026-11-29 ~9:15 PM ET; the number and the normal priority are coordb's. It is the gap `#2502`'s Resolution named as unverified, per agent-utils AGENTS.md: "close it and say what is unverified".

Related: `#2502`, `#2507`, `#2551`, `#2426` (R4).
