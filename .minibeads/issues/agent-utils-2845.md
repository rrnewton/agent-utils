---
title: 'discord-all-cache-answer: Discord All and Threads answer from the server copy at once, upstream behind'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Found by the #2843 decoupling-invariant audit (owner prime directive: refresh speed depends only on client-server round trip, never on Slack/Discord). On Discord, the All (`flat`) view — the default opening view — and the Threads list can never be answered from the server's message cache: `stale_timeline` synthesises All only for Slack and returns None for Threads on non-Slack shapes (vibe-talk/src/cache/sink.rs:2705-2726), and the shadow query has no Discord Flat scope (vibe-talk/src/cache/shadow.rs:413-424). Every All/Threads read therefore waits on Discord's most expensive read (thread inventory plus every thread's messages, vibe-talk/src/discord/threads.rs:1181-1205) under a 90 s budget, while rows the server already holds are never offered. This reproduces the owner's 2026-12-06 screen (20 s toast, hours-old newest row) with serving on and a warm cache.

# Design

Answer Discord All from the copy the way Slack All is answered: Main's newest rows plus the newest held replies of each rooted thread, dated (`as_of`), marked as the server's copy, with the upstream All read behind the answer on the refresh schedule and its findings published by live event. Answer Discord Threads from the copy's thread records plus the latest upstream list merged as `held_for` does for Slack, with its way back said honestly where the copy cannot give one. Keep every identity/access gate (routed, account Verified, scope not blocked); completeness doubts are dated and named via the existing incompleteness machinery, never a reason to wait upstream. Proven-serve (`try_serve`) eligibility is not required to change; cache-first/stand-in is the contract.

# Acceptance Criteria

- With a fake Discord upstream that never answers and a warm copy, All and Threads render the copy's rows before any upstream completion; upstream calls before first render: 0 (load-invariant test, counts and order only).
- After the fake releases a newer row, it reaches the page by live event or the next scheduled read, with no reload.
- Behind reads stay server-scheduled (one per view per schedule period, backoff on failure); page poll cadence never shortens.
- A copy whose thread replies are short says so (dated, reason named) instead of waiting.
- Existing Slack All/Threads and Main/Thread behaviour unchanged; focused cache/ops tests green.

# Notes

From the #2843 audit, V1, paths P1-P5, P8, P13-P14, P16, P18. Deployment host, build and config of the Discord instance are unverified; this violation is present on github/main regardless. Synthetic fixtures only; no live reads for tests.

Resolution (2026-12-09 close pass): `57f2d260b0` — Discord All and Threads answer from the server copy at once, upstream behind; the cold-Main caveat in that commit was #2848 cache-miss-at-once, since landed. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
