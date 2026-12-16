---
title: 'vibe-talk-settings-push-status: Settings says push is live'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:27:33.829631865+00:00
updated_at: 2026-12-16T22:27:33.829631865+00:00
---

# Description

[galaxy vt-snippet030] Owner UI ask via au030-coord: Settings has no positive push indicator. Worse, its service line says messages are checked for every 120 seconds, because live_delivery stays 'poll' even with the tail and bridge sinks both delivering, and push_delivery only feeds the red banner. Add a compact Settings delivery row from the existing health data naming the tail, the sink, the last delivery and any degraded reason. A rate-limited pull is a stale-read notice, not a push failure, so it must never read as push down.
