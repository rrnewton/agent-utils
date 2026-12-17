---
title: 'vibe-talk-paint-landed-pages: delta and Documents pages paint as they land, and edit and delete frames paint at once'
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

Found by the #2843 decoupling re-audit. A delta chain folded each page and drew only at the end, a Documents deep refresh rendered once after its last page, and an edit or delete frame waited out the read lock and a re-read before the reader saw what the frame already knew. A walk back behind held rows also burned its pages on instant pending repeats at one cursor and recorded no pending state, so the walk-end event was dropped.

Out by name: painting the newest page early behind held rows. By construction that page does not reach the reader's anchor, so painting it drops the anchor out of the projection; the single swap under the reader stands, and a gap-cover version would be its own issue.

# Design

Each delta page saying more paints as it lands through the existing settle, re-measured per page and never moving the reader, whatever the read was asked as; the final settle keeps its semantics exactly. Freshness, residency, the owed entry and the thread entry are final-only, an unchanged chain so far paints nothing, the overflow's fourth page paints and the rows and cursor stand while the full read hangs, and a mid-chain failure leaves what landed. Arrivals need no chain base, against the map's first reading: each settle counts its own page from the newest the last left and the jump chip accumulates, so the chain counts whole and a reader who jumped meanwhile counts only what followed. A pending or backed-off walk back stops at that cursor and records it once the newest page is applied, with the recheck backstop a step back arms.

A Documents deep refresh paints each page fresh merged over the held window by key, so the paged-in window and its anchor stand; deletions land only at the final exact render, a mid-chain failure keeps the merged list, the foot is followed only where the reader still stands there, a named place wins at the end, and a refresh generation keeps a superseded refresh from painting at all.

An edit frame merges onto the held copy — the words and their rendered, headed and spoken forms, the edit mark, noise and observation, reactions only where carried, a thread record only where it places — over what only a read knows, labels and a root's record included, standing at the order of now rather than as posted; a delete removes the row with its dismissed and archived marks, the removal record as before. Covered columns redraw with the reader held, a plain channel's drawn constituents are rebuilt and patched under the same hold, and the mutation re-read behind both is unchanged. A tail edit applies only where its version is known newer, a tail delete removes, the replay ledger either way, and a hidden page takes the mutation into the store unpainted, counted as an arrival as well so coming back draws it. A delta copy the server's versions say is older than the store's never regresses an edit. Uncovered views and thread cards keep what they had until the re-read.

# Acceptance Criteria

- Load-invariant tests with routes gated, order, counts and anchor asserted before release: a delta page drawn while the next hangs, the reader held, freshness and the whole chain's count only at the end, overflow and mid-chain failure variants; a Documents first page merged over the deep window with the anchor held and deletions only at the final, and a superseded refresh painting nothing; threaded and plain edit and delete frames painted under a hung read with the reconciliation read still happening, a tail delete and an unversioned tail edit, a hidden mutation drawn on return before its read lands, and the merge, tail version and delta regression guards from the module alone.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing, the plain channel included rather than split. Existing negative controls written when only a read could bring an edit or removal now also turn frame paint off, so each still proves its own rule; a reply to a removed message is opened before the frame, since the row goes with it. No new tuning constants. Unverified: no browser pixel test (the fixture anchor assertions are the floor, and it has no browser scroll anchoring), and the pending walk back, a foot reader's partial delta and a Documents mid-chain failure have no case of their own.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `096ad8bab0`. Each delta page paints as it lands with
the reader held and only the final page claiming freshness, a Documents
deep refresh paints each page fresh merged over the held window so the
window and its anchor stand, and an edit or delete frame paints what it
already knows at once — threaded and plain channels alike — with the
mutation re-read unchanged behind both. Tail edits apply only where their
version is known newer, a delta copy older than the store's never
regresses an edit, and a hidden page takes the mutation into the store
unpainted so coming back draws it. Early paint behind held rows stays out
by name, since it would drop the reader's anchor; a gap-cover version
would be its own issue.
