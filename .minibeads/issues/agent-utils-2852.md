---
title: 'documents-held-first-paint: Documents paints what the server holds before any fetch'
status: closed
priority: 2
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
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

[muse spacecraft-preview] The server half, reconciling the preserved WIP with the landed client:

- The preserved WIP's undiagnosed second hang was one test: a panicking fetcher unwound the spawned flight task before its slot was filled, so a `wait: true` caller awaited a slot nothing could complete, the key stayed running, and a batch would have stranded its queue. The flight now catches the panic and always completes (record, clear, fill, event); a synchronous waiter re-raises it, so the panic layer answers and logs exactly as before, and a behind reader gets a generic internal-error failure, never the panic's words.
- `POST /documents/fetch` answers at once with `{fetching, held}` and runs one single flight per key behind it (concurrent starts, the reader, an explicit download and a queued batch slot all join); completion is store, record outcome, clear flight, publish the `document` live event on both streams, no content and no cursor. `fetch-recent` answers its running/queued attempts at once and runs sequentially, queued counting as fetching. GET and list rows carry skip-when-absent `fetching` / `fetch_error` (nested in the document row GET already answers). The reader lands by event, with a bounded flag poll (past 20 x 15 s) where no event arrives, keeping the landed first paint, generation, fragment, failure-in-place and same-version-no-redraw behaviour; the list re-reads coalesced on an event for a row it holds.
- Explicit download, bulk fetch-visible/since and Refresh keep `wait: true`: their busy cards, progress and counts are the outcome, and the design's behind batch is fetch-recent. No tool fetches today (the document tools and speech prepare read the held copy, pinned by test while a flight is out); a caller under the server's tool reason still waits. Freshness stays awaited (15 s, state-sync `NotChat`); fetch and fetch-recent are asserted `Held` with the fetcher held, `wait: true` a named condition.
- Mention lifetime closed both ways: the store's index guard linearizes the insert with unindexing, a stored-nothing waiter gets `unknown_document` and its event `{stored: false}` alone, and search filters to indexed copies before matching and before `searched`.
- Residuals: flight and last-error state are in memory (a restart leaves the held copy and no flag, which the poll reads as finished); a cache purge does not cancel a flight already out, so its copy can store after the purge, as an in-flight fetch always could; every held open still spends one behind refresh, now single-flighted across devices and explicit runs.

## Resolution (2026-12-17 reconciliation)

Closed as landed in two halves. `1f92297ab6` made the reader and list
paint what the server holds before any fetch — held copy, index identity,
or the bare key, each with its fetching state said in place — and
`35a6f8a1ed` moved the fetch itself behind the answer, with one flight per
key shared by the reader, an explicit download and a queued batch slot,
completion published as a `document` live event, and a bounded flag poll
where no event arrives. The 15 s deadline is now the behind read's bound
and its readable failure over the held copy, never a gate on first paint.
Known limits, named rather than hidden: every held open spends one behind
refresh, flight state doesn't survive a restart, and explicit download
and freshness stay awaited because their outcome is the point.
