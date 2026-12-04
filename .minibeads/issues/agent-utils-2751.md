---
title: 'gate-owner-priority-needs-go-record: gate.py refuses owner priority unless a recorded GO names the exact head sha'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- gate
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

Two lane gates ran at owner priority without the coordinator's GO, on 2026-12-02 and 2026-12-03 (for #2730 and #2644). Nothing in gate.py ties owner priority to a GO.

# Design

- gate.py refuses `--priority owner` unless a GO record names that exact head sha.
- The record is a file under the gate state directory, written by the coordinator's GO command (for example `gate.py go <sha> --by <name> --reason ...`). Lanes can read it but, if possible, not write it.
- The refusal is named.

# Acceptance Criteria

- `--priority owner` without a GO record for the head sha refuses with a named message.
- A GO record for another sha also refuses, and one for the exact sha admits.
- A test covers the three cases.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. To be ranked after #2747. Related: #2730, #2644.
