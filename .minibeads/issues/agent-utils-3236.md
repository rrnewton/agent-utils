---
title: 'vibe-talk-push-doctor: honest push state and a tail watchdog'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T09:55:55.959133513+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 119 via au030-coord. The red banner fired after a restart simply because no bridge had posted yet, since delivery evidence lived in memory alone; live push was healthy, with a sink record ten seconds old. Persist that evidence, use the owner's prose with a dynamic service name, link the banner to a Settings doctor naming tail and sink facts with safe recheck and tail-restart actions, and restart a dead or silent tail automatically from its cursor with bounded backoff. Bridge sinks belong to other processes, so the page reports rather than restarts them.

# Notes

Resolution: landed in 0736552652 (vibe-talk 0.11.0).

Delivery evidence survives restarts, so a quiet gap after a deploy no longer reads as push being down, while a real outage still stands red. The banner uses the owner's words, with the service name and poll interval from configuration, and tapping it opens Settings' doctor. The doctor names the tail's pid, cursor, conversations, restarts and last error, sink deliveries, and why delivery is degraded, with a Recheck and a confirmed restart of this server's own tail beside the facts.

Supervision already restarted a dead child, and it restarts a silent one now too: ten minutes without a record, heartbeats included, ends the stream and the child comes back from its saved cursor, with backoff that stops at its bound so supervision can't become a restart loop. Bridge sinks belong to other processes, so the page reports them and says it can't restart them rather than pretending otherwise.
