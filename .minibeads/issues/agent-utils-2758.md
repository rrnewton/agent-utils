---
title: 'wrkslots-eden-health-probe-daemon: the per-slot Eden health probe reads the client config and calls a dead daemon healthy'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- eden
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

After the user manager restarted on 2026-12-03, `wrkslots eden restart-slot-daemons --dry-run` reported dead per-slot Eden daemons as `already-healthy` in 37 slots. The probe, `eden --config-dir <slot>/.eden-state info <mount>`, answers from the client config on disk, with no daemon involved. Separately, an agent shell runs in a private mount namespace, so `restart-slot-daemons` run from an agent mounts only inside that shell.

# Design

- Probe the daemon itself (its socket, or a live RPC), or read the mount in a way that needs the daemon. Then a dead daemon reads unhealthy and `restart-slot-daemons` restarts it.
- Start each slot daemon through the user manager as a transient service, and probe the mount from the host namespace.

# Acceptance Criteria

- With a stopped daemon (test), the probe reports it unhealthy and the restart path restarts it.
- A live daemon still reads healthy.
- A daemon started from an agent shell is visible from the host namespace, because it is started as a transient service.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed; to be staffed after the restore.
