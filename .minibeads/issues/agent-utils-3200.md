---
title: 'vibe-talk-side-cold-pending: side and counts reads answer dated empty at once'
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

Found by the #2843 decoupling re-audit. Cold, gated or busy Side and counts timeline reads deliberately skipped the dated miss branch because they fail fast, so they waited out the fallback and then errored — but the client reads Side on its poll and visibility paths, so somebody did wait on it.

# Design

Side and counts take the same miss branch as every page read: dated empty or pending at once, the gate named where one withholds rows, one behind read or its armed retry, correction by live event and the landed page. An empty counts page under refresh_failed is unknown counts, never zero. On the client, a dated empty or unknown envelope clears no known scope, thread presence or thread container and creates no empty cover (a nonempty dated first cover stays), and a dated Side list stamps no landed time or read throttle.

# Acceptance Criteria

- Load-invariant tests: cold Side and counts with the provider held answer dated before release, exactly one behind read, and the thread-list event fills the list after release.
- Client tests: a dated empty page or delta preserves known envelope facts and cover.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing: the fails-fast skip around the miss branch is removed (fail-fast still paces the behind read and any residual no-answer path), and the client fold treats dated absent or false envelope facts as unknown.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `dd2112933c`. Side and counts take the same dated
miss as every page read, so a cold, gated or busy read answers dated empty
or pending at once with one behind read and correction by live event,
instead of waiting out the fallback and then erroring on the client's poll
path. An empty counts page under `refresh_failed` is unknown counts, never
zero. On the client, a dated empty or unknown envelope clears no known
scope, thread presence or container and makes no empty cover, while a
nonempty dated first cover stays.
