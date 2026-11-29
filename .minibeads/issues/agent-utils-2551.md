---
title: 'search-fill-unfiltered: an island seam filled during a search lands its rows unfiltered, so rows the search hides stand in the list; then let island seams stand in a search'
status: open
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T01:52:00-05:00
updated_at: 2026-11-29T01:52:00-05:00
---

# Description

An island's gap seam (`#2426` R2: "N messages not loaded" between two islands) fills when tapped (islandview `fill`: an `around` read, folded into the store, then `deps.redraw()`). If that happens while a search is typed, the rows it brings are never judged by the search pass. They stand in the list even when the search hides them.

Found 2026-11-29 while building `#2502`, which for a while let island gap seams stand during a search:
- R4's walk fixture, phone, words "kestrel", Mine chosen. After growing far hit 800, its island's gap seam (`810|1350`) was tapped.
- The fill brought rows 811-816. They stood visible under Mine, though only the owner's far hits are Mine and these rows do not even hold the word. They were still visible 120 frames later, so this is not a late pass.
- The probe: a scratch copy of the walk that dumps what stands before and after the tap (`p2502/dbgfill.py`, `dbgfill2.log` in cl-loading's scratch).

It is unreachable on live today: a typed search's full pass hides island gap seams (they carry no `data-search`, so they count as unmatched rows), and no fill can be tapped. R4's islandview comment assumes it: "a tap still fills", and "its filter hides the rows a fill would bring", which is not so.

`#2502` keeps the seams hidden during a search (liaison 1248). That leaves two things for here:
- A stretch between two islands, once both neighbouring far cards are grown, has no visible control to fill it during a search.
- When nothing stands in the list at all (no held row shown, no far card), the hidden held rows have no line: `#2502`'s walk records such states (one, under Links with a link kind hidden).

# Design

- A fill (or any island redraw) that lands while a search is typed runs the search pass on what it brought, so every filter in force (the words, Links and its kinds, Mine/Theirs, Labels, Whose) hides what it hides. The scroll keeper holds the reader's place through it, and the plan (`#2502`'s lines, the collapse) is drawn again.
- Then island gap seams stand during a search: the full pass exempts them as it exempts far cards' seams, and `#2502`'s barriers and collapse take them in.
- The tap-until-filled walk step moves here from `#2502` (liaison 1247): a collapsed pair under Mine, tapped until the stretch between the two visible items is filled.

# Acceptance Criteria

- A fill during a search runs the search pass on its rows: with Mine, Links, Labels or Whose in force, the rows it brings that the filter hides stand hidden. A walk checks it, and it fails on main.
- The reader's row stays within 0.5 px through each fill (rule 370).
- After each fill the plan is drawn again: `#2502`'s invariant (the lines' counts plus the shown rows are the held rows) holds after every tap.
- Island gap seams stand during a search, and a collapsed pair under Mine, tapped until filled, fills the whole stretch between the two visible items. Each tap loads rows (said by the lines), and the reader's row moves at most 0.5 px.
- The empty-list state of `#2502` has a place for its line once the island seams stand, or the walk records why not.

# Notes

Filed by cl-loading at coordb's request, 2026-11-29 ~1:55 AM ET; the number is coordb's (reserved for this if the liaison chose option (B) for `#2502`, which it did, 1248). Owner fast track, cl-loading's next after `#2502`.

Related: `#2502`, `#2426` (R2, R4), `#2507`.
