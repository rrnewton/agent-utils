---
title: 'search-seam-merge-unwalked: no walk asserts that two "Messages not loaded" seams with nothing loaded between them merge into one, in each filter, with a negative'
status: closed
priority: 2
issue_type: task
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T21:14:00-05:00
updated_at: 2026-11-30T02:10:00-05:00
closed_at: 2026-11-30T02:10:00-05:00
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

## Resolution

Built with `#2551`'s part b, as the Design allowed: the pairs meet only once island seams stand during a search. It landed on main as 5a07657c (gated f3a8dbae, owner gate pass), and has been live since 1:42 AM ET on 11-30.

The check is check_seam_pairs in the R4 walk (search_hits_islands_browser.py). It reads the seams that stand from the DOM: a far card's seam (`data-hit-seam`) or an island's gap seam (`data-island-gap`), shown, not `search-hidden`, not `data-seam-merged`. It runs after every filter step and before and after every fill tap. It asserts that no two seams stand with nothing loaded between them, and that each merged seam has a standing seam before it that it was merged into. No new fixture shape was needed: with island seams standing, a grown far card's island seam meets the next far card's seam.

The acceptance criteria:
- Each filter, on phone, desk and desk2. A scratch copy of the walk prints every merged state instead of the first two (a one-line change, r4c/p2551b/census/). On the page built at f3a8dbae (fingerprint 1310a9bfdb3118da, the same as the page built at the deployed 5a07657c) it found the same 9 states on each profile:
  - Links: on, before the first fill tap; an Other-links kind shown again; Links off;
  - Mine, before the first fill tap;
  - Theirs, then Everyone, over the islands filled under Mine, in both the author scene and filterwalk;
  - Labels (`label:#kestrel`), before the first fill tap.
  Each time a far card's seam was merged into an island's seam (for example "card 780 into island 750|1350"), and the check held in every state: exactly one seam stood for the stretch.
- The seam that stands is a live tap. Every fill scene taps a seam that a far card's seam was merged into (Links 1 of 1 taps, Labels 1 of 1, Mine 1 of 2). Each tap asked one around read, brought rows the filter judged (none it hides standing), and moved the reader at most 0.41 px (rule 370). That held in three walks on f3a8dbae's page, on the combined trees with main 6720dddd and fe518dac, and in the post-deploy guard.
- The negative: a page with collapseSeams disabled fails the new check on phone and desk: "Links on, after growing 740, before fill tap 1 on island seam 750|1350: seams stand with nothing loaded between them: [['island 750|1350', 'card 780']]".
- Existing scenes: their checks are kept, with two deliberate changes coordb approved in `#2551`'s design. The fills now run before the filter steps. filterwalk's Theirs step leaves out the hits its fills hold as rows; the page is right per `#2507`.

Unverified:
- A tap on the standing seam with Theirs or Everyone chosen: those states are checked for the merge, but no tap is made there.
- A pair whose kept seam is a far card's seam: every merge walked keeps an island's seam, because a far card's seam is always the one merged into it.
- desk2 under the negative: it ran on phone and desk only.
