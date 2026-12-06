---
title: 'serve-off-upstream-first: no deployment or token scope waits on upstream for a first row'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-06T12:30:00-05:00
---

# Description

Found by the #2843 decoupling-invariant audit. Decoupled reads require `[message_cache] serve = true` (shipped default false, vibe-talk/src/config.rs:383) and a write-scope caller (`may_serve`, vibe-talk/src/ops.rs:571-573). With serving off, no cache table, or a read-scope token, timeline reads skip the stand-in entirely and await upstream directly (vibe-talk/src/ops.rs:1762, :1870-1880), so first-row latency is upstream latency. The owner's prime directive (refresh proportional to client-server round trip, independent of upstream) cannot hold only for operators who opted in.

# Design

Make the decoupled answer the default posture: a page read is answered from the server's copy at once whenever a copy exists and identity/access gates pass, with upstream behind it; the `serve` switch keeps governing only the proven-current serve if it must govern anything, or serving becomes default-on with the shadow evidence recorded. Read-scope callers get the same dated copy answer as write scope (the copy discloses nothing the token could not read upstream; fills remain write/server-owned). A server with no cache at all answers at once with a dated empty page and refreshes behind (see the cache-miss issue), rather than awaiting upstream. Operator migration: existing `serve = false` configs keep working; the change is what a page read waits on, said in the release notes and the cache status.

# Acceptance Criteria

- Load-invariant tests (fake upstream never answers): with serve off, with no cache table, and with a read-scope token, first render precedes any upstream completion; upstream calls before first render: 0.
- Cache fills remain ungranted to read-scope callers; no read-scope answer writes the cache.
- The owner's cache off/erase switches still erase and stop serving at once.
- Diagnostics/access lines keep saying where each answer came from (`served_from`).

# Notes

From the #2843 audit, V2, paths P1-P5, P7-P8, P13-P14. Related: #384 cache-serve (serving shipped off), #622 cache-first-reads, #1227 poll-storm-stale-thread. Deployment configs are unverified; the code default is the violation.
