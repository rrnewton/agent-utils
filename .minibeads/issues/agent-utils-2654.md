---
title: 'vibe-talk-search-hit-landing-shared-path: the search-hit landing goes through the one target landing, its found hold as an option'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- vibe-talk
created_at: 2026-12-01T08:16:00-05:00
updated_at: 2026-12-01T08:16:00-05:00
---

# Description

`#2617 vibe-talk-jump-target-stays-put` made one shared entry point place a jump target and arm its stay-put hold: `landOnTarget(row, id, place)` in `vibe-talk/web/src/view/channel/targetlanding.ts`, called by the link, bookmark, back-link, reply-arrow and reply-count landings. One landing still places its target another way: the search-hit landing. A search entry lands the reader on the newest hits and holds the landed row through the filter place's found hold (`#2423`/`#2346`, `holdFilterRow`), and a far search card grows by an around read and keeps the card's place (`growAround`). Neither goes through the shared entry point.

That is the one remaining landing path outside the shared one, named in `#2617`'s Notes. It stays for now because the found hold is what lets the found message survive the search closing, with reader-moved guards of its own; arming the jump anchor beside it without reconciling the two would be two holds on one row.

# Design

Route the search-hit landing through `landOnTarget`, with the filter's found hold expressed as a `landOnTarget` option (an options bag on the shared call, not more positional arguments and not a second hold): the shared landing places the row and arms the stay-put hold, and the option carries what the found hold must still guarantee as the search closes (the found message keeps its place, subject to the reader having moved). When this lands, no landing path places a target outside the shared entry point.

# Acceptance Criteria

- Search-hit landing goes through `landOnTarget`, with the filter's found hold expressed as a `landOnTarget` option, not a second hold.
- The found message keeps its place as the search closes exactly as `#2423` requires, and the static check that the stay-put hold is armed only in the shared module still passes.
- The search, filter-place and R4 search-hit suites stay green.

# Notes

Number allocated by coordb on 2026-12-01. Filed by mu-jumpstay, issue file only, as the one follow-up named by `#2617`.

Related: `#2617` (the shared target landing), `#2423` (the found-message hold), `#2426` R4 (far search hits).
