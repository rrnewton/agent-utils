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
updated_at: 2026-12-01T15:02:00-05:00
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

2026-12-01 (cl-flaketriage), with the #2463 lane's finding (its scope hunt, a write trap and a frame log in instrumented scratch copies of the walk): `island_seam_in_view` positions the seam once (the walk's own `scrollTop += seam.y - (target - 120)`, then a reader scroll of 120 px) and then waits for the list to stand still, while a fill that the positioning scroll itself started is still landing. `islandview.onScroll` fills a seam that stands in the band; that fill (an `around` timeline read of 50 rows, about 950 px) lands inside the walk's quiet/still window, and the redraw stands the seam below the rows it inserted, about 900 to 1025 px past its target, with no further scroll write. `ISLAND_STILL_JS` then sees the seam standing still at its new, out-of-view place and the wholly-in-view check fails. Seen on main and on #2463's heads alike, about 1 in 96 each under a 25% CPU quota. So the page behaves as designed (the fill comes toward the reader); the walk judges while a read it started is still landing (owner rule 346).

Design: the walk counts the channel reads the page has out (`browser_waits.CHANNEL_READS_JS`, from #2540, installed on the context before the page loads) and, after the still-wait, waits for them to land (`wait_channel_reads_settled`) and for the list to stand still again before it judges the seam; when a fill it started has moved the seam out of view, it positions it again (bounded attempts, each on conditions only), and the failure names every attempt. Proof: a route that holds the `around` read until released shows the old walk judging before the fill lands, and the new one waiting for it.

Why late_fill passes `fill_held=True` (keep it): that scene holds its seam's fill at the fake server on purpose, so the read the reader's scroll asks answers only once the words and Mine are in; the fake answers a held read on its own after 20 s. A settle that waited for that read would let it land before the search, with no filter, and the scene would then wait for a landing that already happened ("the fill of island seam ... never landed", seen in the first version of this change). So the read settle is skipped exactly where the walk holds the fill itself; everywhere else the walk waits for the fills its positioning starts.
