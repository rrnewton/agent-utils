---
title: 'page-route-cache-answer: the non-threading channel view answers from the copy like the timeline does'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-06T12:30:00-05:00
---

# Description

Found by the #2843 decoupling-invariant audit. Channels without threads render through `/page` (vibe-talk/web/src/view/channel/readcore.ts:2717), whose server operation answers from the cache only for tool reads (vibe-talk/src/ops.rs:5095-5103); the page's own read fetches upstream and waits, bounded only by the client's 20 s give-up. Discord with thread_api=off and bridges without thread timelines take this path for every first row and refresh.

# Design

Give `/page` the timeline's contract for page callers: a newest page the copy holds answers at once, dated, with the upstream page read behind it on the refresh schedule; a miss answers dated-empty at once and publishes on landing (sharing the cache-miss issue's mechanism). Range walks (`since`) keep their coverage rules; a step back keeps the older-step contract. Tool reads keep their existing cache behaviour.

# Acceptance Criteria

- Load-invariant test: non-threading fake, warm copy, upstream never answers — first row renders before release; upstream calls before first render: 0.
- Cold copy renders the dated empty state at once and publishes on release with no second client read.
- `/page` span/step-back semantics and cursors unchanged for landed reads; existing page tests green.

# Notes

From the #2843 audit, V7, path P22. Related: #649 voice-agent-tools (the tool-read cache branch this extends to page callers).
