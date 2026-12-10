---
title: 'documents-held-first-paint: Documents paints what the server holds before any fetch'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-06T12:30:00-05:00
---

# Description

Found by the #2843 decoupling-invariant audit (adjacent to the channel-row invariant, same shape; #2059 S2 already names fetch-gated first paints in Documents). A document the server does not hold waits on a GitHub/paste fetch under a 15 s deadline before its first rendered line (vibe-talk/src/documents.rs:1031, :2796-2822), producing the "{who} did not answer within 15 s" timeout on slow upstreams.

# Design

Paint first, fetch behind: the Documents list and reader render every held copy and held index fact at once; a fetch for an unheld or stale document starts behind the paint and its result replaces the held copy by the existing live/update path, with the fetching state said in place. The 15 s deadline stays as the behind read's bound and its readable failure, never as a gate on first paint. Where nothing is held, the at-once state says fetching, with the document's identity from the index.

# Acceptance Criteria

- Load-invariant test: fetcher never answers, held copy present — held text renders with 0 fetch completions before first render; on release the fresh copy replaces it with no extra client fetch beyond the one behind read.
- Unheld document renders its fetching state before release (order assertion).
- Timeout still produces the readable 15 s sentence, in place, over the held copy where one exists.

# Notes

From the #2843 audit, V8, path P23. Related: #2059 vibe-talk-ui-latency-architecture-review S2, #2241 vibe-talk-document-load-502-readable (the deadline's origin; kept, moved behind the paint).

[muse spacecraft-preview] Correction found while implementing, and the implementation taken literally as written above:

- A held copy had no fetch before this change at all, and no staleness fact or threshold exists: the reader fetched only where content was absent, and the server answered a cached copy without calling its fetcher. The acceptance above therefore adds new behaviour rather than decoupling an existing wait for held copies: **every held open now spends one behind `refresh: true` upstream fetch** — list tap, Back, search, relative link and deep link alike, a credentialed or command-backed source included — and a failure of that read stands in place over a good copy. No age threshold was invented, and no freshness check precedes it (that would be a second upstream read, and some sources fetch the whole copy to answer a version).
- There was no existing live/update path for the reader either: no document event or stream frame, and the sole poll redraws list rows only. The update path is the fetch POST's own promise, left unawaited by the client: it already carries completion, the typed failure and the exact 15 s sentence, so the server spawns nothing and the wire does not change. Its connection is held for at most that deadline, a page close drops the handler, and no pending state is shared across devices.
- The list opens any card at once; the reader resolves `open()` at its first paint (held copy, index identity plus fetching state, or the bare key plus fetching state where unindexed), with one single-flight fetch per key and a generation guard so a superseded open paints nothing. The one upstream read is that POST; a changed, unreadable or previously unheld copy then takes one local re-GET of this server's own copy, while a same-version answer re-reads and redraws nothing. A followed `#fragment` lands on the first content and never re-scrolls on a changed copy. Explicit download, bulk fetch, Refresh and fetch-recent keep their awaited shape.
- The POST route itself still awaits its upstream before answering, so the state-sync inventory keeps it `NotChat` rather than `Held`; its stale bounds were corrected there (fetch and freshness 15 s, fetch-recent serial to 20 x 15 s) and the local document reads stay `Zero`.
- Named residuals: opening a row an explicit download or bulk run already holds busy can spend a second upstream fetch (no single-flight is shared between them and the reader, and none exists on the server); a changed copy redraws in place even while it is being read aloud or scrolled, which the literal acceptance implies; the fetching and in-place failure notices are not read-aloud blocks, so they shift no block index.
