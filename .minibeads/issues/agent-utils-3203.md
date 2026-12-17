---
title: 'vibe-talk-transcript-pending-open: an unclassified transcript day answers pending at once'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-10T12:00:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Provisional, au030 block: the number is from a reserved block and is not yet confirmed upstream.

Found by the #2843 decoupling re-audit. An unclassified transcript thread whose page was answered dated polled for the landed read for the whole timeline fallback, including before steps whose walk never keeps that landed key, then answered 404. The web index only contains store-classed rows, so this is mostly the direct API and a store-error or race case in the page.

# Design

The landed poll is deleted. A newest, unclassified, dated page answers 200 at once with classification_pending (omitted when false), its dated fields preserved and its rows, summaries, thread and cursors cleared, has_more false and returned zero, because dated held rows may be an ordinary thread. Unclassified without a dated page is the real 404, and an unclassified before step is 404 at once: a legitimate cursor was issued only after classification. Pending does not claim a read is running this instant, since a dated page may be schedule-spent or claim-held. The client re-reads on its follow interval regardless of following, bounded, adopts the first real answer whole including its cursor, reruns the bounded target or anchor walk it was headed for, shows a 404 once and stops, and stops at the cap with a visible status.

# Acceptance Criteria

- Load-invariant tests with the provider held and a 60s fallback: a cold day is pending before release then reads its chunks, an ordinary thread is 404 once its page lands, a held before step is 404 at once, and dated held ordinary rows are pending with every row cleared.
- Client tests: the interval retry while not following, the landed cursor adopted and the target reached, the cap, and a 404 shown once.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `04d91b5163`. The landed poll is gone: a newest,
unclassified, dated page answers 200 at once with `classification_pending`
and its rows cleared, unclassified without a dated page is the real 404,
and an unclassified before step is 404 immediately instead of polling for
a walk that never keeps that key. Pending doesn't claim a read is running
this instant. The client re-reads on its follow interval whether it's
following or not, adopts the first real answer whole including its cursor,
reruns the walk it was headed for, and stops at a cap with the status said
out loud.
