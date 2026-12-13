---
title: 'agentctl-manage-pin-help-vs-behaviour: manage --pin and its help disagree about who takes over'
status: closed
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`agentctl manage NAME --pin` sets `pinned` but leaves `managed_by` unchanged. `--help` says `with neither --by nor --clear, the calling agent takes over`. A plain `manage NAME` then moves the agent and keeps the pin.

# Design

- Make behaviour and help agree. Decide whether `--pin` alone takes over, or whether the help says that `--pin` only pins.

# Acceptance Criteria

- `manage NAME --pin` does what its help says, shown by a test.
- A plain `manage NAME` after it behaves as documented.
- The help text matches.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Low priority. Unstaffed.

[spacecraft-preview] Closed: help says --pin/--unpin only change pinned; test pins manager unchanged and plain manage keeps pin.
