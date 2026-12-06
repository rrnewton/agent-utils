---
title: 'slackthread-place-cache-first: narrowed channels and placement reads answer from held rows'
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

Found by the #2843 decoupling-invariant audit. Two smaller arms of the same shape: a Slack channel narrowed to one thread (SlackThread shape) has no stale answer (vibe-talk/src/cache/sink.rs:2715-2717), so its reads wait upstream like Discord All did; and place/reply-place reads are not cache-first eligible (vibe-talk/src/cache_first.rs:433-452), waiting 10 s on upstream (0 only while the provider limited lately, vibe-talk/src/ops.rs:2581-2595) before a live reply is placed into its thread.

# Design

For SlackThread, answer from the copy's Main scope (which holds the thread's rows) dated, with the thread record the page carries rebuilt from held facts or said absent; upstream behind. For place/reply-place, answer placement from held rows at once (the copy usually knows the thread; where it does not, keep the row visibly unplaced in Main as today) and let the behind read correct placement by live event, exactly as a cache-first refresh corrects served rows. The reads that exist to ask the provider what the server does not know keep asking — behind the answer.

# Acceptance Criteria

- Load-invariant tests: SlackThread fake with warm copy renders before upstream release (0 upstream completions before first render); an unplaced live reply renders in its thread from held facts with 0 upstream calls, and a contradicting behind read corrects it by event.
- Placement correctness cases from #308 live-reply-in-main stay green.
- No placement answer claims a thread the copy does not support: unsupported stays unplaced and said.

# Notes

From the #2843 audit, V5, paths P7, P11-P12. Lower severity than the Discord All issue; same fix shape, may land together or after.
