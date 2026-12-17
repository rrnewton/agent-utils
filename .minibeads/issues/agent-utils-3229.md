---
title: 'vibe-talk-settings-push-status: Settings says push is live'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:27:33.829631865+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner UI ask via au030-coord: Settings has no positive push indicator. Worse, its service line says messages are checked for every 120 seconds, because live_delivery stays 'poll' even with the tail and bridge sinks both delivering, and push_delivery only feeds the red banner. Add a compact Settings delivery row from the existing health data naming the tail, the sink, the last delivery and any degraded reason. A rate-limited pull is a stale-read notice, not a push failure, so it must never read as push down.

# Notes

Resolution: landed in 6d82ebcc3b (vibe-talk 0.9.4), with the Settings screenshot scene corrected in 24aabb3914.

Settings says whether push delivery is live. One row in the Server head carries the same facts as the banner, drawn by the same render and refreshed on the same half-minute read: live names the event stream, the bridge sink and when each last delivered, and says polling only reconciles; degraded names the missing half and how stale messages may be. The service line also stopped claiming new messages are checked for every two minutes, because push delivers them and polling only reconciles.

A rate-limited pull can't read as push down, since nothing about one is in those facts at all; the row says a rate-limited re-read delays the refresh rather than push. A server that expects no push shows no row, just as it shows no banner. #3236 later put the doctor under this row.
