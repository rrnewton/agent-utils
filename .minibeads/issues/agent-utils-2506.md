---
title: 'right-thread-loses-place-on-left-scroll: with two columns and a thread open on the right, scrolling the left list during a search sends the right thread to its top when the search clears'
status: closed
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-30T05:52:00-05:00
closed_at: 2026-11-30T05:52:00-05:00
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

## Resolution

Fixed on main as 947f74e5 (gated 2d5d0cf5: owner gate pass, 262 steps, nothing failed, incomplete or known-red). Live since 5:03 AM ET on 11-30, with a clean 15-minute watch.

The cause, found by a probe:
- placeFilterAnchor (filterplace.ts) skips a column's placement on the clear when the reader moved since the anchor was taken (`#1894`).
- It asked scrollkeep's one page-wide reader-input stamp, which a wheel on ANY list sets. So the reader's wheel on the left list during the search read as the reader moving the thread on the right, and the right column was never put back.
- Control: the same left move made by the scroll owner, with no reader input, was put back.

The fix:
- scrollkeep.ts: each watched list also keeps its own reader-input stamp; new `userMovedSinceIn(area, mark)`.
- main.js: filterplace's `userMovedSince` asks it for the column being placed. filterplace.ts is unchanged.
- A list never watched has not moved. On the page, the right column's list is armed before any search (wheel, touch and pointer listeners on #side-scroll).
- A wheel on the right column itself during a search still leaves that thread at its top after the clear, as `#1894` says, now per list.

The acceptance criteria:
- The R4 walk's `open-thread` scene, desk2 two columns, now turns the reader's wheel on the LEFT list among the far cards, then clicks a far card, then clears. The thread on the right stands within 0.00 px, in 3 of 3 runs on the gated page and in the post-deploy guard.
- It fails on main's page: "desk2-1920: the thread on the right showed ['9017', ... '9028'] mid-thread and ['250', '9000', ... '9007'] after the clear".
- The fix wired back to the page-wide stamp fails on the same line, word for word.
- A tests/js case: input on one list is not input on another, and a list never watched has not moved. It fails against a page-wide `userMovedSinceIn`.
- Owner-UI matrix: desk2 light and dark, before and after. The right thread is HELD at 0.00 px after the clear; on main it is LOST. Phone was shot too: one list, where the change cannot act.

Post-deploy guard, LOCAL, fixtures only:
- The page was built from an export of 947f74e5: fingerprint 9c642adda85beb8f, the gated page's.
- The deployed binary, copied to scratch, carries `userMovedSinceIn` (9 times).
- All rc 0: the R4 walk, two_column, two_column_splitter, search_typing_stays, filter_place, search_clear_stays, scroll_stability, islands_server (the deployed binary) and reload_place (the deployed binary).
- Two of those were reruns after my harness slips, not page results: the R4 walk first ran without its web-root variable, and reload_place without the binary in place.

Unverified:
- Real devices: the walk's wheel is Playwright's synthetic wheel; a trackpad's momentum events were not tried.
- Desk 1280 was not shot in the matrix (one column in that fixture, where the change cannot act); the walk's desk profile covers it.
- `#2463` (mu-typingstays, filterplace.ts) is not on main yet. Whichever lands second rebases and runs the other's walks.
