---
title: 'agent-teams-backpressure: fail fast with a distinct code when a destination has stuck messages'
status: open
priority: 3
issue_type: task
labels:
- agent-teams
created_at: 2026-11-02T16:26:35.760597235+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[opus 5.5] Queued by the coordinator (2026-10-28 to 2026-11-02). when a destination (team@host or route) has stuck messages (deferred/accepted-not-delivered older than ~15 min, or >=3), new sends to it fail fast with a distinct exit code naming the oldest stuck id and reason (override --queue-anyway); 'accepted' must progress to a delivery receipt within T or alarm; agent-teams status shows per-destination health; watcher escalates to coordinator then owner. Owner wants errors at the sender, not silent outbox piles. Next agent-teams lane after #722 fix lands.

# Notes

## Status

[spacecraft-preview] Landed slice: sender backpressure exits 77 and queues
nothing at 3 unsettled messages for the same team and host, or one over
15 minutes old, naming the oldest id, state and reason. `--queue-anyway`
overrides it, and a same-key retry answers first. Terminal and presented
rows do not count. It is a fail-fast scan, not a lock.

Remaining: accepted-to-receipt alarm, per-destination status health, and
watcher escalation to coordinator then owner. This issue stays open.

[spacecraft-preview] Verified against d54e275c88, and the status note above
holds. Exit 77 backpressure stands in rs/agent-teams/src/cli.rs with its age
and count boundaries tested, and --queue-anyway overrides it.

Remaining, as stated: an alarm when accepted doesn't reach a delivery receipt
within T, per-destination health in status, and watcher escalation to the
coordinator and then the owner. One addition — the scan keys on team@host
only, so the "or route" half of the original ask isn't covered either. #904
carries delivery outcomes and shouldn't be read as covering the age alarm.
