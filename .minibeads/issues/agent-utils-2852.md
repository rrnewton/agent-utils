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
