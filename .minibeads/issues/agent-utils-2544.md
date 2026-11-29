---
title: 'search-clear-fold-moves-reader: a search clear with the reader on a far card moved the folded message 66 px on main 0dbaf822, with page writes (hot host, 412x915 by touch)'
status: open
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
- hot-host
created_at: 2026-11-28T22:26:00-05:00
updated_at: 2026-11-28T22:26:00-05:00
---

# Description

The R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`, `#2426`) failed its clear-fold check on main 0dbaf822's page, 2026-11-28 at 10:17 PM ET. It ran at 412x915 by touch, under CPUQuota 50%, at load1 463:

"phone-412: the reader's message 640 moved 66.00 px through the clear (from 357.8 to 423.8; writers ['165->10818 writeHold < restoreScroll < preservingScroll < ... < renderServerSearch', '10818->5423 eval < UtilityScript.evaluate < UtilityScript.<anonymous>', '3520->3314 writeHold < restoreScroll < preservingScroll < holdingReader < Object.holdingReader', '3314->0 Object.holdRowAt < Object.holdRowAt < placeFilterAnchor < ... < inColumn'])"

- The check: the reader stands on a far search card and clears the search, with every read held on the wire. The clear folds that card whole into the store as an island of one (R4, no read). The folded message must stand where its card stood (rule 370: at most 0.5 px). Here it moved 66 px.
- Unlike `#2538`, the list was moved by the page's own writes. The last four `scrollTop` writes listed are the scroll keeper's holds: `holdingReader`'s restore, then `placeFilterAnchor`'s `holdRowAt` to 0. The list shows the last four writes since the walk began recording, so some of them may come from before the clear.
- It was caught by the instrumented copy of the walk used for `#2538`, one of 14 runs on main's page at load1 229-463. The same check passed in round 1 of `#2538`'s A/B (no quota, load1 143-233), 10 of 10 on the 39df6cec page and 10 of 10 on 0dbaf822's.
- A real reader could meet this: a clear that moves what they were reading, through the page's own holds, on a busy device.

# Design

- First reproduce it, with the walk's write log widened to every write since the clear (not the last four) and the stack of each. Use the hot or quota form, alternating main's page with the deployed 39df6cec page, to see whether it predates `#2490` and `#2527`.
- Then name which hold moved the folded row and why: the reader's hold, placed against a card that the fold replaces, or the filter anchor's placement after the clear.
- The fix is in the page; the walk keeps the check as it is.

# Acceptance Criteria

- The clear-fold check passes N of N under the hot or quota form, where it fails today, with load1 recorded.
- A walk check, or a unit test of the hold, that fails on the culprit tree and passes after.
- A clear with the reader on a far card keeps the folded message within 0.5 px.

# Notes

Filed by cl-loading at coordb's request, 2026-11-28 ~10:30 PM ET; the number is coordb's. Kept apart from `#2538`, whose failure is a walk artifact (Playwright's scroll into view, with no page write).

Related: `#2426` (R4), `#2538`, `#2507`.
