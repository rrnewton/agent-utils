---
title: 'vibe-talk-directory-pending-first: the channel directory answers kept or pending, walking and naming behind'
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

Found by the #2843 decoupling re-audit (R4). Kept directory pages existed (#2963 vibe-talk-directory-cold-search), but a cold or over-thirty-minutes Slack search still awaited one listing page inline, every answer re-named up to a page of DMs and group DMs on the read, a bridge had no stale serving, and the route had no deadline.

# Design

`discover_channels` is a local-state read in the two real providers: kept named pages, fresh or dated at any age until evicted, never upstream and never naming. One new field, `pending` (implying partial, no cursor, the held prefix), means repoll the identical request; no new trait method. The handler's existing post-answer refresh spawn does the recorded work behind it: shared kept machinery (wanted/in-flight/failures/claim/generation), Slack exact cursors before the chain with each named page filed as it lands, a bridge's exact keys newest first, a stored failure surfacing only when its page is missing. The router never skips a pending provider and refreshes providers concurrently. The page repolls identical requests bounded, replacing the segment, spending no auto-continuations.

# Acceptance Criteria

- Load-invariant tests: gated Slack listing and naming, a gap after a kept prefix and an exact cursor a changed chain no longer reaches, a gated bridge cold/stale/denied, any-age retention, the router not skipping a pending provider, and the real route held in state_sync.
- Client tests: pending fills with identical URLs, prefix replaced, no auto-continue burn, timers stop on close/new search/reset, the limit offers Try again for the stored request, dated-complete unpolled.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `9c6c74f826`. `discover_channels` is a local-state
read in both real providers: kept named pages, fresh or dated at any age
until evicted, never upstream and never naming. One `pending` field means
repoll the identical request, and the handler's refresh spawn does the
recorded work behind it — Slack's exact cursors before the chain with each
named page filed as it lands, a bridge's exact keys newest first, and a
stored failure surfacing only where its page is missing. The router never
skips a pending provider and refreshes providers concurrently, and the
page repolls boundedly without spending auto-continuations. The vibe-talk
0.4.0 changelog names it: the channel directory answers kept or pending.
