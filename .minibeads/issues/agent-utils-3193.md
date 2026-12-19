---
title: 'turnover-persistent-behind-transient: refresh detects a unit file behind a transient before stopping it'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- services
created_at: 2026-12-18T21:40:00Z
updated_at: 2026-12-18T21:40:00Z
---

# Description

[galaxy-preview] Daily turnover on 2026-12-18 rolled back the hermit
bridge and exited 1, and it'll repeat every night. An enabled
persistent copy of `agentctl-slack-449-hermit.service` was installed
on 2026-12-17 while the transient bridge kept running. Discovery
classifies the live unit as transient, the refresh stops it, and
systemd keeps the name loaded from the persistent definition, so
`wait_unloaded` spends its full 10 seconds and the new snapshot never
starts. Rollback was healthy, which makes this a permanent daily
failure rather than an outage.

The refresh should detect a unit file behind a transient before it
stops anything. It can then handle that shape deliberately or refuse
it by name with the operator window it needs, instead of reporting
that another unit or client still refers to it. Tests should cover an
enabled persistent copy, a disabled one if systemd treats it
differently, and the ordinary transient that still refreshes.

The host fix stays separate: an operator reloads the user manager and
restarts the bridge onto its persistent definition. This issue tracks
only the code detection.

The operator switch on 2026-12-18 showed the sharper hazard. systemd
kept the in-memory transient through stop and daemon-reload, then
deleted the persistent file when that transient finally unloaded. The
operator restored and re-enabled it, and the bridge is active with
`Transient=no`. Detection before stopping anything therefore prevents
data loss, not just a failed refresh; a code path that stops first and
inspects later can destroy the definition it meant to adopt.
