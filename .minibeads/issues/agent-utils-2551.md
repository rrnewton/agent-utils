---
title: 'search-fill-unfiltered: an island seam filled during a search lands its rows unfiltered, so rows the search hides stand in the list; then let island seams stand in a search'
status: closed
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T01:52:00-05:00
updated_at: 2026-11-30T02:05:00-05:00
closed_at: 2026-11-30T02:05:00-05:00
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

Split (liaison 1261), by cl-loading, 2026-11-29: part a, a fill landing during a search lands filtered, shipped on its own from main. Part b, island seams standing in a search plus the tap-until-filled walk, stays open here.

Part a landed as 47a05777 (gated head 8d676667) and has been live since 1:01 PM ET (deploy b616f5be -> 47a05777; the 15-min watch clean).
- The fix: readcore's island `redraw` dep runs the search's pass where a filter chooses rows (`readRunsSuspended`), inside the same anchored mutation (as `#262` does for a step back). islandview's `filtering` and `redraw` comments now say what is true.
- On main a fill could land during a search only late: the reader reaches an island seam with no search standing (its fill is asked), types the words and chooses Mine, then the read answers. Every row it brought stood.
- The R4 walk's new scene, late-fill, checks it. On main's page it failed on phone, desk and desk2 ("brought 50 rows, and 50 that Mine hides stand"; desk2 49 of 50). On the fix, 0 rows outside Mine stand, and the reader's row moves 0.00 px.
- Gate: the owner gate on 8d676667 was red only on search-typing-stays-browser, `#2463`'s recorded case (big-mid-slow, frame 9, row 258). Its solo rerun was green, and pwa-installability was rerun on 8d676667's own binary, green. The liaison accepted the evidence (1278).
- Post-deploy guard, on a local server at 47a05777 with fixtures only, 1:20-1:30 PM ET: late-fill on phone, desk and desk2, the full R4 walk, islands, link-island, and islands-server on the deployed binary. All rc 0. late-fill: 50 rows brought, 50 hidden by Mine (desk2: 49 hidden, the owner's 880 shown); the reader's row moved 0.00 px.

Part b waits:
- It is stacked on `#2502` (branch cl-loading/2551-fill-search) and lands after `#2502`.
- It waits for `#2557 filter-walk-past-far-cards`'s fix (mu-filterwalk), and does not deploy before that fix is on main: its seams standing in a search make `#2557` easier to reach.
- When it rebases, it drops the readcore hunk that part a landed.

Related: `#2502`, `#2426` (R2, R4), `#2507`, `#2557`, `#2463`, `#262`.

## Resolution

Both parts are live. Part a is 47a05777 (above). Part b landed on main as 5a07657c, replayed from the gated f3a8dbae. The owner gate passed with 250 steps and no failed, incomplete or known-red step; the liaison accepted the evidence (1318). It deployed at 1:42 AM ET on 11-30, and the 15-min watch was clean. The count of `data-island-gap` in the binary went from 6 to 10.

Part b's page change: searchrows.ts lets an island's gap seam (`data-island-gap`) stand in both of the search's passes. The seam is no message and is never judged; it is the control that fills the stretch it stands for. A far card's seam with nothing loaded between it and the island's seam is merged into the island's seam (`#2502`'s collapseSeams), and the island's seam stays the live tap. The rebase dropped the readcore hunk that part a had landed, and the wait on `#2557` ended when its fix went live (033d879f).

The acceptance criteria:
- A fill during a search runs the search pass on its rows. The R4 walk (search_hits_islands_browser.py) taps an island's seam during a search and checks that none of the rows the filter hides stand:
  - Mine (the author filter): 2 taps brought 100 rows, 98 of them hidden;
  - Links: 1 tap, 50 rows, 49 hidden;
  - Labels (`label:#kestrel`, scene label-fill): 1 tap, 50 rows, 47 hidden;
  - part a's late-fill: 50 rows brought late, 50 hidden by Mine.
  Three negatives fail, each on phone and desk:
  - main's page, at "no island gap seam stands while the search does";
  - the seam exemption without part a's search pass, at "the fill of island seam 810|1350 brought 50 rows, and 49 the search's filter hides stand";
  - collapseSeams disabled, at "seams stand with nothing loaded between them" (`#2584`).
  Not walked: a fill tapped with Theirs chosen. Theirs and Everyone are walked over islands filled under Mine (filterwalk and the author scene), and the hits the fills hold stand as rows there.
- The reader's row: at most 0.41 px through every fill and growth, and the press of a seam-carried line 0.00 px (rule 370). That held in three walks on f3a8dbae's page, once on each combined tree (main 6720dddd and fe518dac with part b), and in the post-deploy guard.
- After each fill the plan is drawn again: fill_island_seams checks `#2502`'s invariant after every tap. The owner-UI matrix (78 stills: phone, desk and desk2, light and dark, keyboard up or field focused, Discuss open) found held = shown + said in every cell.
- Island seams stand during a search. In the matrix, an island seam stands in all 42 cells on f3a8dbae's page and in none of the 36 on main's. Under Mine, the island's seam 810|1350, into which far card 840's seam was merged, was tapped until the stretch to the next far card was loaded: 800..840, then 840..880 (phone and desk; on desk2 seam 770|1350 took 760..800, then 800..840). Each tap loaded rows, said by the lines, and the reader moved at most 0.41 px.
- The empty-list state: `#2502`'s walk recorded one state where nothing stood to carry a line (the Other links hidden, 71 held). With part b it no longer occurs: 0 such states in every run, on phone, desk and desk2. The fills now run before the filter steps and island seams stand, so something stands in that state. The walk does not record which item carries the line there.

The walk's other changes, approved in coordb's design OK:
- The fills run before the filter steps, and each step's expected cards leave out the hits the fills hold as rows. The `#2557` stopgap is gone.
- filterwalk's Theirs step leaves out the Theirs hits its two fills load as rows, as its Everyone step did, and asserts they stand as rows. With island seams standing, both of its presses fill; the page is right per `#2507`.

Post-deploy guard, on a local server at 5a07657c with fixtures only (never the live page), 2:00-2:12 AM ET on 11-30. The page built at 5a07657c has the gated page's fingerprint (1310a9bfdb3118da). Every step was rc 0:
- the full R4 walk (the fills on every profile, `#2584`'s 9 merged-pair states on each, worst move 0.41 px, the press 0.00 px, 0 empty-list states);
- the gap press, dark and light;
- search_unmatched, search_typing_stays, filter_walk_note, link_island and islands;
- islands_server, on a copy of the deployed binary.

Unverified: real devices (the walks and the matrix run in headless Chromium); a fill tapped with Theirs chosen.

The evidence, in cl-loading's scratch, r4c/p2551b/:
- ev/ with ev-summary.txt, ev-b/ and ev-c/ (the reruns after the lane's own harness slips, disclosed);
- matrix/ with BUILD.txt and NOTES.txt;
- design-review.md: the advisory review by ui-rules R-numbers;
- ev-fe518dac/: the combined-tree check;
- guard-5a07657c/: the post-deploy guard.
