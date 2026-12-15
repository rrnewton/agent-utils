---
title: 'direct-report-unowned: free-floating lanes of other teams do not count against the root'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T23:37:41+00:00
updated_at: 2026-12-14T23:37:41+00:00
---

# Description

[spacecraft-preview] The direct-report cap (#3015
agentctl-direct-report-cap) counts every live free-floating record at the
designated coordinator, because `agentctl tree` hangs it there. In a shared
registry that charges one coordinator for lanes it does not own: unowned
records and other teams' lanes whose `managed_by` edge resolves to nobody
here can fill the cap alone, so the coordinator's own start refuses while
its recorded team is small.

Tree display, watcher routing and `send --to-manager` fallback are not the
bug and do not change. Only cap arithmetic does.

# Design

- Counted existing reports are live records with a resolved in-registry
  `managed_by` edge, cycle cuts included. Unmanaged records and records
  whose edge resolves to nobody here (another registry, a stale token)
  count for nobody.
- The agent a start creates still counts once against its effective
  manager, edge or no edge, so a start into a full recorded
  span still refuses. The unowned lane it leaves counts for nobody
  afterwards, by the same rule. An adopt warning likewise includes the adopted agent.
- `manage` to a manager and `delegate` count the moved lanes under their
  new resolved edge; clearing an edge un-owns a lane and is never refused
  by the root's span. A free-floating lane may still be delegated.
- Both editions carry the same rule, with help and guide text updated.

# Acceptance Criteria

- A root at the cap only through unowned or other-registry lanes can start
  its own lane; recorded reports at the cap still refuse, including a
  no-edges start.
- Tests in both editions cover unmanaged, other-registry and recorded
  reports.

# Notes

Fixed in the misc stack at agentctl 0.11.1, both editions, focused tests
green; open until it lands. `--takes-reports` takes only counted recorded
reports, while a standalone `delegate` of free-floating lanes stays.
