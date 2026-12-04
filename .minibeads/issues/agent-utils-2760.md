---
title: 'agentctl-restore-muse-startup-timeouts: restore --boot times out on large teams of Muse lanes and leaves revives incomplete'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- restore
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

After the user manager restarted on 2026-12-03, `restore --boot` timed out twice against its unit's 30-minute `TimeoutStartSec`.
- Each Muse revive waits the default 30 s startup check, then marks `launch incomplete` while the candidate keeps running. Readiness took longer while the model API returned 503s.
- 48 agents need about 45-75 s each.
- A record whose pane got a new Herdr terminal id, but whose recorded pid is provably dead, was left as `death unverifiable`.

# Design

- Restore scales its unit timeout with the team, or runs agents in parallel with a cap.
- Use a per-harness startup default suited to Muse, or take it from the profile.
- A revive marked incomplete that later sees its candidate live completes itself, with no manual rerun.
- A record with a new terminal id and a provably dead pid is retired or relaunched.

# Acceptance Criteria

- A restore of many stand-in agents with slow readiness finishes within its timeout, shown by a test with injected readiness delays.
- An incomplete revive whose candidate becomes ready completes on its own.
- A record with a dead pid and a new terminal id is retired or relaunched, not left unverifiable.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed.

2026-12-04: two gaps carried over through this issue's review rounds are filed as #2787 agentctl-restore-fresh-prompt-lineage-and-teams-serial (P1). A revive-fresh that the completion pass completes loses the FRESH prompt and the lineage entry, and restore-teams runs registries one after another.
