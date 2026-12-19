---
title: 'services-refresh-slot-owner: a refreshed headless unit transfers its slot like restore'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- services
created_at: 2026-12-19T18:00:00Z
updated_at: 2026-12-19T18:00:00Z
---

# Description

[galaxy-preview] `services refresh` restarts a headless unit without
transferring its wrkslots slot to the new harness process. Restore
already does this with `wrkslots transfer-owner`, generation check
and live-owner refusal included, but refresh only proves the wrapper
answers its control socket. The slot lease therefore keeps naming the
old process, its heartbeat goes stale, and later owner-checked work
refuses even though the refreshed agent is healthy.

Refresh should reuse restore's slot-binding path after a headless
restart, before it calls the unit healthy. A refused transfer needs
the same rollback treatment as failed health, and rollback has to bind
the slot back to the process it restores. Tests should cover a slotted
headless refresh, an unslotted one, a live recorded owner refusing the
transfer, and rollback after transfer failure.
