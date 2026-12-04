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
updated_at: 2026-12-04T14:00:00-05:00
---

# Description

After the user manager restarted on 2026-12-03, `wrkslots eden restart-slot-daemons --dry-run` reported dead per-slot Eden daemons as `already-healthy` in 37 slots. The probe, `eden --config-dir <slot>/.eden-state info <mount>`, answers from the client config on disk, with no daemon involved. Separately, an agent shell runs in a private mount namespace, so `restart-slot-daemons` run from an agent mounts only inside that shell.

# Design

- Probe the daemon itself: the daemon socket (path from `eden --config-dir <dir> socket --no-check`; `eden socket --help` shows `--no-check  Print the socket path even if it doesn't exist`) must accept a connection, `eden info` counts as identity only, and the mount must answer from the host namespace (`sl -R <mount> root` through a transient user-manager service, never a scope). Then a dead daemon reads unhealthy and `restart-slot-daemons` restarts it.
- Start each slot daemon only through the user manager: `systemctl --user start` of the slot's own `edenfs@` unit, so the mount lands in the host namespace. Start only from inactive/failed with the template loaded; any other unit state refuses by name. No unit files, no daemon-reload, no enable.
- Configuration, empty/unset by default: `eden_hand_unit_patterns` (at most four `{slot}` unit-name patterns for hand-started daemons; an already-served slot refuses) and `eden_probe_slice` (slice for the probe service; absent means the manager's default).

# Acceptance Criteria

- With a stopped daemon (test), the probe reports it unhealthy and the restart path restarts it.
- A live daemon still reads healthy.
- A daemon started from an agent shell is visible from the host namespace, because it is started through the user manager.
- A dry run never contacts the user manager; an unreachable manager refuses each slot and starts nothing.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed; to be staffed after the restore.
Implemented by mu-edenprobe: agentctl restore allows 200 s per slot for the verb; the verb enforces a 180 s per-slot deadline across a slot's checkouts (every subprocess and socket timeout clipped to the time left) and writes each JSON row as its slot finishes, and restore salvages complete rows from truncated verb output, so a slow or killed verb cannot lose every slot's rows. Known-red: wrkslotsd `validation_exclusion::tests::trusted_root_uses_configured_candidate_on_same_filesystem` is TMPDIR-sensitive, passes only with host temp (the gate's #2383 exception); #2788.
