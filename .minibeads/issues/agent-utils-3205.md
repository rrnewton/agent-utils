---
title: 'vibe-talk-read-lock-preempt: a superseded or reader-entered read preempts the one read lock, and a drawn jump target ends the wait'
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

Found by the #2843 decoupling re-audit. One read held the channel's only lock for its whole chain — delta pages and the walk back included, each wire wait bounded but the chain long — so a view or channel switch, or a thread selected in the other column, queued behind a hung poll and showed blank or stale rows meanwhile. A jump whose target was already drawn likewise waited for the lock to go quiet before looking at the row.

Visibility resuming the stream in parallel, cold reopen without the attach gate, and bounding untimed fetches are the next bundle, not this issue.

# Design

One lock still, because parallel reads would race the shared store, whose delta fold is cursor-guarded per view but not version-guarded per copy. The holder gains an identity — a timeline context, or a plain channel's id, judged by identity and never by generation, which every same-column claimant bumps — its options, and one cancellation for its whole chain. A claimant preempts where the holder is superseded (its own column, another identity, any reason) or the claimant is the reader's act in the other column (an own act, or an enter or pull read); the same identity never preempts, and background reads queue and coalesce as before. The successor queues with priority, the holder is aborted, and at release a victim whose identity is still its column's is requeued with every reason merged into any read queued there, so a reset is never collapsed into a delta. The timed read runs on the holder's controller where one is given, its timeout still leaving an abandoned answer on the wire; an abort is never said as offline. An aborted holder leaves quietly, checked again after the walk back that swallows its fetch errors, delta pages already folded standing (the cursor advanced with each, a superseded view's marked landed hidden), replays settled as failed so a partial chain answers for no tail edit, and its sent record dropped.

Every jump wait that names a message — a deep link's, a link jump's after the channel and after the place, and Back's anchor in the column it returns to — also ends the moment that row is drawn, saved rows included, since the seek tries arriving first and a read landing after holds the landed row. A jump naming no message keeps the whole wait.

The honest cost: flipping views against a slow upstream now starts a server read per flip where the queue coalesced. Aborting closes the client socket, not necessarily the server's upstream read; the decoupling work makes this cheap on routed paths, which is why it is now affordable.

# Acceptance Criteria

- Load-invariant tests with routes gated, asserted after settle with no timer expired: a switch draws before the hung poll is released, with no offline pill and no requeued victim; a side thread is read first and the still-current victim re-read exactly once, the poll's own side read collapsed; a live message under its own view's poll preempts nothing; the lock alone proves priority, merged reasons and the superseded drop; a drawn jump target lands under a hung read and the read landing after holds it.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing. The page fixture's fetch honours its signal centrally and a current browser's AbortController stands by default, one search test naming its absence. No new tuning constants. Unverified: an abort landing inside the walk back and a partial chain's replay settle are coded and unit-adjacent but have no page case of their own, and no browser pixel test was added.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `096ad8bab0`. One lock still guards the shared store,
but its holder now has an identity and one cancellation for its whole
chain: a superseded holder or a reader's act in the other column preempts,
the same identity never does, background reads queue and coalesce as
before, and a victim whose identity is still its column's requeues with
every reason merged, so a reset is never collapsed into a delta. Jumps
that name a message also end the moment that row is drawn, saved rows
included. The honest cost stands as written — flipping views against a
slow upstream starts a server read per flip, which the decoupling work is
what makes affordable. No browser pixel test covers this, and an abort
inside the walk back has no page case of its own.
