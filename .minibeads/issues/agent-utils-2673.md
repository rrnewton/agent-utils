---
title: 'vibe-talk-islands-seam-not-in-view-on-main: on phone-412 the island seam below the list''s middle is left off screen after growing 800, on main'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-01T09:57:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `vibe-talk.check.search-hits-islands-browser` failed on a gate of f9ffbe2ed, which is main b6b41fd6d plus an agentctl-only change, so main produces this red:

`AssertionError: phone-412: Mine chosen, after growing 800: island seam 860|1350 does not stand wholly in view below the list's middle, tappable`

The seam it names was standing and not hidden, but its top was at 1169.6 px and its bottom at 1213.6 px, below the list's foot at 766.0 px (the bar's foot 204.2, the middle 383.0), so it was not tappable: after the list grew by 800 the walk's seam was off screen below the list.

The same assertion failed on the heads of the lane working on #2463 (seams 850|1350 and 770|1350), and that lane owns the mechanism hunt for #2463; this red is on a head without #2463's change, so it is not caused by it.

# Design

- From the failing walk (`vibe-talk/tests/search_hits_islands_browser.py`, `fill_island_seams` then `island_seam_in_view`), find what scrolls the seam into the region below the middle after growth, and whether the walk checks it before the page has settled (a condition wait, not a sleep) or the page really leaves the seam off screen.
- Coordinate with the #2463 lane, so the two hunts share evidence and one fix.

# Acceptance Criteria

- The cause is named with evidence: a walk fault (fixed to wait on the settled condition) or a page fault (fixed in the page).
- The walk passes repeatedly on main with the host above 75% CPU (runs and load1 in Notes).

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb (liaison 1416); the number is from coordb. No commit between f9ffbe2ed and main 5b96ed514 touches the walk; the page changed in #2624 since. Related: #2426, #2463, owner rule 346. No known-red entry (#2536).
