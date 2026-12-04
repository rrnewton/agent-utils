---
title: 'agentctl-retire-interrupted-revive: a record whose interrupted revive left no pane and has a successor cannot be retired'
status: open
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`agentctl stop NAME --retire-dead-native` refuses with rc 75 (`revive incomplete; run doctor`) for a record whose interrupted revive's candidate pane is gone and whose successor exists.
- `doctor` names only pane-missing.
- `revive --dry-run` only plans a relaunch.
- `watch` flags the record every cycle.

# Design

- `--retire-dead-native`, or a named flag, archives such a record. It keeps the attempt as evidence and does not relaunch.
- `doctor` names that recovery.

# Acceptance Criteria

- A record with an interrupted revive, no candidate pane and an existing successor is archived by the stop form, with the attempt kept.
- `doctor` names the recovery, and no relaunch happens.
- A test covers it.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Low priority. Unstaffed.
