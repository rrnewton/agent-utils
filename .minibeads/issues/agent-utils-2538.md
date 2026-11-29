---
title: 'search-hit-seam-tap-moves-list: on main 0dbaf822 a tap on a far search card''s seam moved the list 124 px at 412x915 by touch, with no write from the page (nightly main gate)'
status: open
priority: 0
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-28T21:44:00-05:00
updated_at: 2026-11-28T21:44:00-05:00
---

# Description

The nightly gate on main 0dbaf822 (run 1795917684887229014-fc661bfe, 2026-11-28) failed `vibe-talk.check.search-hits-islands-browser`, the R4 walk of `#2426` (far search hits stand as islands of one):

"phone-412: tapping 700's seam scrolled the list -124.0 px (writes since: ['0->5287 eval < UtilityScript.evaluate < UtilityScript.<anonymous>'])"

- The failing check is the walk's `tap_still`, in its `interrupt-page` scene. A tap on a far card's "Messages not loaded" seam must not move the list (at most 1 px). It is the tap itself that moved the list, before any read was answered.
- The walk records every write to the list's `scrollTop`. The only one listed is the walk's own placement before the tap (0 to 5287). Nothing on the page wrote `scrollTop` during the tap. The 124 px came from a layout change or from the browser itself (a scroll into view, or scroll anchoring).
- The same walk passed on R4's gate (7bb83be0) and on R4's post-deploy guard on the deployed 39df6cec page.
- Page commits since 39df6cec:
  - 7af83750: the Labels button's Pinned pill (`#2489`).
  - 398dcc6a and 904057ca: the search date hint, a caption line in the search bar's own sheet (`#2490`; the bar's height and top layout).
  - 0dbaf822: a reader's own scroll before a read starts cancels its start-follow (`#2527`; read follow and scroll holding).
- The liaison treats this as a possible live regression (1233). Rule 370: a row being read moves at most 0.5 px.

# Design

- First, measure whether the page is the cause. Run the R4 walk at 412x915 by touch, 10 runs each on the 39df6cec page and on the 0dbaf822 page. Use the same test file (unchanged between them), alternate the pages, and record load1 per run.
- If 0dbaf822 fails and 39df6cec does not, bisect over the deploys between them (7af83750, 03f0f184, 0dbaf822) and the commits under each. Then name the commit, and the mechanism by which a tap moves the list without a write.
- The fix, or a revert of the culprit, is an owner fast-track.
- If both pages fail alike, it is the walk's or the host's, and the walk is fixed instead, with that evidence.

# Acceptance Criteria

- On main's page the R4 walk passes 10 of 10 at 412x915 by touch, alternated with a control and with load1 recorded.
- A walk check (or the existing `tap_still`) fails on the culprit's page and passes after the fix.
- A tap on a far card's seam moves nothing: at most 1 px at the tap, and rule 370 for the grown hit.

# Notes

Filed by cl-loading at coordb's request, 2026-11-28 ~9:45 PM ET; the number is coordb's. It holds `#2507`'s gate until the cause is known, because `#2507`'s R4 re-run on 0dbaf822 has to be read against this baseline.

Related: `#2426` (R4), `#2489`, `#2490`, `#2527`, `#2507`.
