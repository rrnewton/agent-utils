---
title: 'cache-miss-at-once: a read the copy cannot answer returns dated and empty at once, then publishes'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Found by the #2843 decoupling-invariant audit. When the copy holds nothing servable (cold channel/thread, first visit, post-erase), a non-fail-fast timeline read waits past its stand-in deadline for upstream (vibe-talk/src/ops.rs:3087-3142, `running.await` at :3111): up to the backend's 90 s budget server-side, 20 s to the client's give-up toast. First visits — the moment decoupling matters most — are the worst case.

# Design

Answer a cache-miss read at once with an empty, dated page that says the copy holds nothing yet and a refresh is under way (the older-step path's shape: `older_fallback`, vibe-talk/src/ops.rs:1979-1992, with its pending/event contract). Start exactly one behind read under the refresh claim and schedule; when it lands, publish its rows by live event (as cache-first refreshes already do, ops.rs:3240-3260) so the page renders them with no second read. Refusals the cache may not hide (expired cursor, access answers) keep arriving as the next read's answer via the landed-refusal path, or by an immediate error event if the page cannot learn otherwise — the design note for the fix chooses, and says why. Fail-fast reads (side/counts) keep their contract.

# Acceptance Criteria

- Load-invariant test: cold copy, fake upstream never answers. The first answer renders (dated empty/refreshing state) before upstream release; upstream calls before first render: 0 completed, exactly 1 started behind.
- On release, rows render from the live event with no additional client timeline read (count reads: the one behind read only).
- A second concurrent reader of the same cold view starts no second upstream read (single-flight count: 1).
- Expired-cursor and access refusals still reach the page and recover as today (P10 paths green).

# Notes

From the #2843 audit, V4, paths P2, P7, P8, P10. Related: #611 timeline-read-failures (stand-in), #622 cache-first-reads (held case), #2264 older pending/event shape reused here.

Resolution (2026-12-09 close pass): `6fd1dba9da` — a cold timeline read returns dated and empty at once, one behind read runs, and its rows publish by live event (contract/retry chain followed); the restart re-proving case is #2962 vibe-talk-restart-reprove-serve-stale. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
