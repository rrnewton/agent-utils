---
title: 'vibe-talk-push-doctor: honest push state and a tail watchdog'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T09:55:55.959133513+00:00
updated_at: 2026-12-17T09:55:55.959133513+00:00
---

# Description

[galaxy vt-snippet030] Owner request 119 via au030-coord. The red banner fired after a restart simply because no bridge had posted yet, since delivery evidence lived in memory alone; live push was healthy, with a sink record ten seconds old. Persist that evidence, use the owner's prose with a dynamic service name, link the banner to a Settings doctor naming tail and sink facts with safe recheck and tail-restart actions, and restart a dead or silent tail automatically from its cursor with bounded backoff. Bridge sinks belong to other processes, so the page reports rather than restarts them.
