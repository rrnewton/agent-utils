---
title: 'vibe-talk-no-copy-dated-answer: no copy, unrouted and untagged timeline reads answer dated at once'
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

Found by the #2843 decoupling re-audit. When the copy was closed, failed or unrouted, for a bridge or narrowed channel's thread list, and for untagged timeline reads, page-shaped reads waited on upstream — exactly when upstream is likeliest sick. Search during restart re-proving was refused rather than served dated under the timeline's own predicate.

# Design

The sink classifies instead of declining: no copy, a failed copy read, an unrouted channel and an unsupported thread list are named reasons, while whole rows, an unsupported query shape and a route that changed under the read keep the caller's path. Page-shaped timeline answers are dated empty at once with one behind read where a routed client exists (none for a channel the router itself cannot route, and a kept refusal never defeats the next dated answer); a no-copy landed page is kept past one poll, miss-only, so a filled copy is never passed over. The page route's newest read keeps and publishes its no-copy behind page under claim and schedule discipline, and its step back answers pending at the same cursor when unrouted or closed. Untagged or unknown-word HTTP timeline reads are decoupled at the HTTP handler only, under a server-assigned page-untagged reason; internal untagged recap and tool reads, and span, count and message tool reads, stay in-band. Search alone may serve under the fingerprint stale-serve predicate, labelled stale_serve on the wire and never claiming the whole history; suspended and mismatched providers are still refused, and fills, mentions and labels keep the strict gate.

# Acceptance Criteria

- Load-invariant tests with the provider held: no-copy timeline and page newest (the landed page still found past the ordinary landed window), a bridge thread list by event, an untagged HTTP read, and search served labelled while re-proving with suspended and mismatched still refused.

# Notes

## Implementation

Implemented as designed, uncommitted at the time of writing. A sink with no copy subsystem expected at all (no lifecycle started and no cache ever installed, a test or tool state) keeps the in-band path rather than claiming a copy failed.

## Resolution (2026-12-17 reconciliation)

Closed as landed in `dd2112933c`, with `1429733702` and `8aac63eb79`
following the new answers in the browser setups. The sink classifies
instead of declining, so no copy, a failed copy read, an unrouted channel
and an unsupported thread list are named reasons, and page-shaped reads
answer dated empty at once with one behind read where a routed client
exists. A no-copy landed page is kept past one poll, miss-only, and the
page route keeps and publishes its no-copy page under claim and schedule
discipline. Untagged HTTP timeline reads decouple at the handler under a
server-assigned reason while internal recap, tool, span and count reads
stay in-band. Search serves labelled while re-proving; suspended and
mismatched providers are still refused, and fills, mentions and labels
keep the strict gate.
