---
title: 'turnover-incomplete-snapshot-refusal: a turnover that finds a half-built snapshot of its candidate commit fails the whole run'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- turnover
created_at: 2026-11-28T16:16:00-05:00
updated_at: 2026-11-28T16:16:00-05:00
---

# Description

The scheduled services turnover of 2026-11-23, 5:30 AM ET, refreshed nothing. After building its candidate it stopped with:

    agentctl: .../services/snapshots/bb47bad2d352 already exists and is not a complete snapshot; remove it and build again

A second builder was building the same commit on the same timer minute: the host's global agentctl moved to bb47bad2 at 5:32 AM ET. The turnover found that builder's half-built directory and failed outright. Every service stayed on its old snapshot for that day.

Found during #2510, while explaining why the services had fallen days behind main. The directory from that run is still on the host.

**Already fixed on main?** #2110 (`agentctl-turnover-snapshot-build-race`, 9f0cf8f3, 2026-11-22 7:17 PM PT) makes snapshot creation exclusive per commit:
- the builder takes a per-snapshot lock;
- a complete snapshot of the same commit counts as success;
- a directory left incomplete by a dead builder is moved aside under a dot name instead of blocking the build.

The 11-23 turnover ran with a global agentctl built from 5f27c179 (2026-11-22 8:02 AM PT), which predates 9f0cf8f3. The global agentctl the turnover runs today contains it.

# Design

- No new code is expected. Confirm, from main's `services/snapshot.rs` and its tests, that the 11-23 sequence is covered: a concurrent builder of the same commit holding the lock, and a leftover incomplete directory from a builder that died. Add a test only for any part that is not covered.
- Clearing the leftover directory from 11-23 is a host operation for the coordinator's maintenance window.

# Acceptance Criteria

- main's tests cover both halves of the 11-23 sequence, or a new test does: a second builder of the same commit waits for or reuses the first one's snapshot, and an incomplete directory from a dead builder does not fail the run.
- The next scheduled turnovers run with a build that contains 9f0cf8f3 and do not fail on an incomplete snapshot.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned).
Related: #2110 (the fix on main), #2510 (the stale services this left behind).
