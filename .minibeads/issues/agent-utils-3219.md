---
title: 'vibe-talk-viewed-thread-silently-stale: the thread on screen outranks All refresh, and a refused refresh says so'
status: in_progress
priority: 0
issue_type: bug
created_at: 2026-12-15T19:10:00.000000000+00:00
updated_at: 2026-12-15T19:10:00.000000000+00:00
---

# Description

[pluto vt-rel030] Owner, 2026-12-15 14:06 ET: a thread silently missed agent replies, with no warning on refresh while native Slack showed them.

Slack itself rate-limited `conversations.replies` only twice that afternoon. Those two answers halved the learned ceiling from 20 to 5 a minute, and refresh keeps three quarters, so every cache-first refresh in the workspace shared three replies calls a minute. Three channels open in All, each wanting dozens of thread reads at the viewed thread's own priority, spent them; waiters race rather than queue, and a thread read needs several calls, so it couldn't finish inside its wait budget. Live push can't help a thread rooted before the newest history page. The 0.5.9 refresh cap made it somewhat worse (five calls became three), though the halving learned ceiling is the bigger cause.

The thread a page is polling now refreshes at a person's priority, still bounded by its per-view schedule and claim and still waiting out a real Retry-After. A budget refusal also keeps a stale reason, and the pill says "Showing messages as of HH:MM · Slack rate-limited" at once rather than waiting for the copy to pass two minutes.
