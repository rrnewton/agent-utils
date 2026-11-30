---
title: 'search-unmatched-count-spans-cards: the hidden run''s "N unmatched messages" line counts across placed far cards and island seams, so after a growth it says 60 where 10 are between'
status: closed
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T21:10:00-05:00
closed_at: 2026-11-29T21:10:00-05:00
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

## Resolution

Landed on main as 2a2ba1ba, live since 8:41 PM ET on 2026-11-29 (its 15-minute watch clean). Three commits, replayed from the gated 81c4136b (owner gate: pass, 260 steps, no failed or incomplete step):
- 98dfdd8f: while a filter chooses rows, a standing far card, its seam or an island's gap seam is a barrier (seams.ts `seamPlan`, searchrows.ts `seamsFor`). A hidden stretch ends at a barrier, its line counts only that stretch, and a press shows only that stretch (`openSearchGap` stops at a barrier). With no row shown on its side, the line stands after the barrier it began after, pressable (liaison 1247). Two seams with nothing loaded between them stand as one: the first stays, each next one is marked `data-seam-merged` and hidden by the stylesheet (liaisons 1222, 1247). Placing, rebuilding or clearing far cards draws the lines again (olderwalks `seamsChanged`).
- 61041fb8: `#2544`'s follow-up: the walk's clear check waits for a still list before it measures.
- 2a2ba1ba: the walk asserts that pressing a line a seam carries holds what stood just above its stretch within 0.5 px. It landed second after `#2552` (7a7dee7b), as the liaison required (1250).

The acceptance criteria:
- The count. The R4 walk asserts, while a search stands, that the lines' counts plus the shown held messages equal the held messages: at the end of every scene's search, after every growth, and after every filter step (Links on and off, a link kind hidden and shown, Mine, Theirs, Everyone, and Labels in the label scene). After growing a far hit under Links on desk2, the two lines below it say 10 and 10, and the sum holds (70 held, 1 shown, the lines say 69). Main's page, in the same cell, says 10 and then 59 across the island's gap seam and the far cards (matrix cell links-edge-grown, before and after). On main's page (7a7dee7b) the walk fails on phone, desk and desk2: "the unmatched lines say 0 and 0 held messages are shown, but 50 are held" (49 on desk2).
- The double seams. In `#2507`'s case (the -mine cells: two "Messages not loaded" seams with nothing visible between them), 21 held messages lie between the seams. The page now says them: "Messages not loaded / … 21 unmatched messages · Jan 5, Mon … / Messages not loaded", in the -mine and -seamline cells on phone, desk and desk2, light and dark. Main's cells show the two seams with an empty band and fail the walk's count check. That is the evidence the liaison set for this criterion (1248). Unverified: two seams with nothing loaded between them merge into one by the code above, but no walk scene builds that pair in each filter and asserts one seam, and no negative fails on it.
- No rule-370 move. In the three round-4 walks on phone, desk and desk2, the worst move measured is 0.44 px (a growth). All 33 clears stand within 0.00 px. The press of a line a seam carries moves what stood above its stretch 0.00 px; on `#2502`'s page before `#2552` the same check fails at 373, 449 and 729 px.

The evidence (cl-loading's scratch, r4c/p2502/):
- ev4/ (81c4136b, load1 142-244): the full tests/js glob 3552 of 3552, the page's 2656 tests in six shards, the R4 walk three times, the negatives above, 29 related walks (among them `#2545`'s five and `#2552`'s gap press in dark and light), and the owner-UI matrix, 84 stills in matrix4/ with 0 failed cells.
- combo/: the second-lander check after `#2576`. 81c4136b replayed onto 3edacfd8 (c41fd4f1), with its own release build: tests/js 3565 of 3565, 2656 page tests, `#2576`'s settings_echo walk, the R4 walk and the gap press, all passing at load1 up to 329.
- guard/: the post-deploy guard, on a local server with fixtures only, at 2a2ba1ba with a copy of the deployed binary (byte-equal), 9:00-9:10 PM ET, load1 175-191. The page built there is the one c41fd4f1 built (same fingerprint). All passed: the R4 walk (the counts held in every state, the press 0.00 px on phone, desk and desk2, 11 clears within 0.00 px, the worst growth 0.44 px), the gap press in dark and light, search_unmatched, islands, and, on the deployed binary itself, islands_server and `#2576`'s settings_echo.

Still open elsewhere: `#2548` (the tall-card phone-author top-edge scene) waited for this and can start. `#2551`'s part b (a fill during a search lands its rows unfiltered) stays open.
