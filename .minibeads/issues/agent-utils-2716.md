---
title: 'agentctl-retire-dead-pane-missing-record: a dead record whose Herdr agent still resolves but whose pane is gone cannot be retired'
status: open
priority: 2
issue_type: bug
assignee: mu-bootrecovery2
labels:
- agentctl
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T21:04:00-05:00
---

# Description

A dead managed record cannot be retired when its pid is gone and its Herdr agent entry still resolves, but its pane reads `pane_not_found`:
- `stop --retire-dead-native` refuses with `the recorded Herdr agent still exists`;
- a plain `stop --expected-token` refuses with `cannot prove supported idle shell generation: pane_not_found`;
- `doctor` reports pane-missing and repairs nothing.

34 of another team's records are stuck this way.

# Design

- One stop form archives such a record when the harness is provably dead (its pid is gone and no live process holds its session) and the pane reads `pane_not_found`.
- It never closes or kills anything that is alive, and it keeps the record as evidence.
- `doctor` names that repair.

# Acceptance Criteria

- Against a fake Herdr, a record with a dead pid, a resolving agent and a missing pane is archived by the stop form, with evidence kept.
- The same record with a live pid or a live pane is refused, and nothing is closed.
- `doctor` names the repair for that state.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-bootrecovery, after #2687 (same retire code). Related: #2687, #2662.

Restaffed 2026-12-03 with mu-bootrecovery2 (was mu-bootrecovery).
