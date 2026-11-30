---
title: 'search-gap-press-moves-reader: pressing an "N unmatched messages" line moves the list, so what the reader looked at jumps by hundreds of pixels instead of the stretch opening in place'
status: closed
priority: 1
issue_type: bug
assignee: mu-gappress
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T05:05:00-05:00
updated_at: 2026-11-29T05:05:00-05:00
---

# Description

While a search stands with a filter choosing rows, a hidden stretch of held messages is said by a pressable line, "… N unmatched messages …" (`#439 search-unmatched-separators`). A press shows the stretch (searchrows.ts `openSearchGap`). The stretch should open in place: what stands just above it stays where it was. Instead the list moves.

The reason: `openSearchGap` holds the scroll with `preservingScroll(applySearch, "other")`. That holds the page's reading row (a jump's landed row, a held filter row, else the first row on screen; scrollkeep.ts `captureScroll`), not the line that was pressed. When that row is not near the press, the list is put back around it.

Measured 2026-11-29 by cl-loading with the R4 walk fixture (`search_hits_islands_browser.py`):
- The author scene: word "kestrel", Mine chosen, one far card grown. The movement is of what stood just above the opened stretch, across the press.
- The pressed line was tapped where the reader sees it, at the spot `document.elementFromPoint` confirms.
- Where it was not in view, it was first brought there as the walk's `to_middle` does: the list put there, then a scroll of the reader's own.

| Page | Line pressed | phone 412 | desk 1280 | desk2 1920 |
|---|---|---|---|---|
| main e860b782 | carried by a row | 256 px | 6 px | 6 px |
| `#2502`'s head | carried by a row | 241 px | 6 px | 6 px |
| `#2502`'s head | carried by the seam after the last far card | 372 px | 449 px | 729 px |

- In the last row the list landed at about 4921-4933 px every time, wherever the reader stood before the press (4192-4561 px).
- The probes are a scratch copy of the walk that presses a row-carried line (`p2502/rowpress/rowpress_walk2.py`, logs `web-e860b782-3.log` and `web-2502b-3.log`) and `#2502`'s walk step (`p2502/fix2/author-new4.log`), in cl-loading's scratch.

`#2502` adds the seam-carried line ("… 50 unmatched messages …" right after the last far card, liaison 1247 a), so the press is reachable from one more place. Its walk taps one, checks that the stretch it said is shown, and reports the movement without asserting it, naming this issue.

# Design

A press holds the pressed line's place: what stands just above the stretch it opens stays where it was, within 0.5 px (rule 370).
- For a line below its row or seam, that is the row or seam itself.
- For a line above its row, it is the thing standing before that row.
- The page's reading row is not used as the anchor for this change. The reader's hand just named the place.

The other `preservingScroll(…, "other")` callers keep their anchors. This is about the press only.

# Acceptance Criteria

- Pressing a gap line, whether a row or a seam carries it and whether it stands above or below, keeps what stood just above the opened stretch within 0.5 px, on phone, desk and desk2.
- A walk checks it, and it fails on main for the row-carried line on the phone (256 px).
- `#2502`'s walk step asserts the movement instead of reporting it.
- The press still shows exactly the stretch the line said, and the counts still add up (`#2502`'s invariant).

# Notes

Filed by cl-loading at coordb's request, 2026-11-29 ~5:05 AM ET. The number is coordb's, and the liaison ranks it (rule 370, owner-visible). Found while building `#2502`'s press step.

Related: `#2502`, `#439`, `#2426` (R4), `#2545` (scroll keeper reader attribution).

Fixed by mu-gappress: a search gap's press now holds what stands just above the opened stretch through the scroll owner, and the `#2200` seam landing (`intoView` of the first opened row) no longer runs for a search gap (liaison 1262: the opened rows appear below the pressed line, in place, and the reader scrolls to them). Card and unpack gaps keep that landing as they are; they may want the same review later, but that is not in this change.

## Resolution

Landed on main as 7a7dee7b5 and live 2026-11-29 6:36 PM ET (deploy watch clean; the deployed binary carries the fix). A press on an unmatched line now holds what stands just above the opened stretch within 0.5 px on phone, desk and desk2, for lines above and below their row, checked by the new `search_gap_press_browser` walk (dag step `search-gap-press-browser`), which fails on the old page. Remaining, by design: `#2502` rebases onto this head and its walk asserts the seam-carried press; card and unpack gaps keep the seam landing and may want the same review later.
