---
title: 'search-hits-islands-walk-hygiene: small fixes to R4 walk and its comments (review-7bb8 notes) and a real page move beside the synthetic one'
status: open
priority: 3
issue_type: task
assignee: cl-loading
labels:
- vibe-talk
- tests
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

Notes from R4's reviews on `vibe-talk/tests/search_hits_islands_browser.py` and the code around it, none of them a red:
- review-7bb8 notes:
  - the W-A proof nit: "grow-answered" is logged on the server before the page has processed the answer;
  - growAround's interface comment does not explain `anchored`;
  - the DAG comment's scene-run count was off (since fixed when the DAG comment was rewritten for `#2507`; check it);
  - the fixture's 20 s hold backstop is a clock wait (it fails red, never falsely green);
  - `grow_apart = False` in `finally` is a no-op;
  - an orphaned doc comment sits above `viewOldestMs`.
- b241's C (the synthetic page move):
  - interrupt-page and closed-moved move the list with a scroll-owner write through the page's top-level `scrollKeeping`. Whether its scroll event counts as the reader's is decided by the page's 1 s owner-write window (`#2545`), so they are hot-host sensitive.
  - It is also narrower than the real paths: a real late answer or chip toggle rebuilds the placement (`clearServerHits` plus re-insert), where the synthetic move shifts every row uniformly.

# Design

- Fix the nits in one small test-and-comment commit.
- Log "grow-answered" once the page has drawn the answer (or wait on the page's state instead).
- Replace the 20 s hold backstop with a condition wait under the hang backstop.
- Add a real page move beside the synthetic one: tap an off bucket chip while the growth is held. That is a click outside `#scroll-area`, so it adds no input stamp, and it exercises `toggleBucket`'s rebuild and `intoView`.

# Acceptance Criteria

- The walk passes 3x on all profiles with the changes.
- The real-move variant fails on R4's c0256cd9-era code where the synthetic one passed, or the commit records that it does not.
- No clock waits remain in the walk beyond the hang backstop.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It collects the review-7bb8 notes and R4's review b241, C.

Related: `#2426` (R4), `#2545`, `#2538`.
