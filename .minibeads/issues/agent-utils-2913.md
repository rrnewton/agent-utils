---
title: 'wsl-host-recovery-gaps: mount-wait alerting, herdr unit adoption, idle-pane identity, recovery judging'
status: open
priority: 2
issue_type: bug
external_ref: gh-372
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Umbrella to split; do not implement this umbrella whole. Filed from GitHub gh-372 (open). A WSL host reboot left a team down about 20 hours; four gaps stacked: (1) the mount wait looped silently with no escalation; (2) the herdr-server unit restart-looped when a server already ran outside it, killing restore; (3) restore refused a recorded idle pane whose reported session equals the record; (4) recovery judging reported none. Comments add archived records blocking adoption as native-session duplicates, and an adopted coordinator whose anchor cannot be replaced after reboot.

Disposition 2026-12-08: open umbrella. Split it into narrow issues before any implementation: the mount-wait alerting part, the herdr unit adoption part, and the archived-duplicate adoption part, with a recorded disposition for recovery judging. The idle-shell and idle-pane identity part overlaps #2882 idle shells, so route it there instead of duplicating it. The adopted-coordinator anchor part overlaps #2914 adopted-coordinator-retire, so route it there. Do not implement this umbrella whole.

# Design

For the narrow parts when split: (1) the mount wait escalates after a bounded interval through a registry-independent channel and records the cause in health output. (2) The herdr unit adopts an existing healthy server on the same socket or exits 0. (3) Archived-only session duplicates do not block adoption. The idle-pane identity rule and the anchor case stay with #2882 idle shells and #2914 adopted-coordinator-retire.

# Acceptance Criteria

- This umbrella is split into the narrow mount, unit-adoption, and archived-duplicate issues, with recovery judging given a recorded disposition, and then closed as split.
- Each split part has a regression test or a recorded disposition.
- Mount-wait alert fires without the registry mounted.
- Restore succeeds when herdr was started outside its unit.
- Adoption succeeds when only archived records carry the session id.

# Notes

GitHub gh-372 (2026-12-06), with two field comments the same day.
