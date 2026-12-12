---
title: 'gate-known-red-list-blob-hash: gate rows record the known-red list they used, and land-main exempts only when it is main''s'
status: open
priority: 2
issue_type: task
assignee: cl-flaketriage
labels:
- gate
- known-red
created_at: 2026-12-01T16:19:00-05:00
updated_at: 2026-12-01T16:19:00-05:00
---

# Description

#2536: land-main exempts a known-red step only when SOURCE's validation/known-red.toml is the same file as main's. But gate.py reads the list from $GATE_KNOWN_RED when that is set, and the row does not say which list it used, so a gate can label a step from a list that is in no tree.

# Design

- gate.py records the git blob hash of the list it read (or "none") in the row, beside known_red_match.
- land-main exempts a step only when that hash equals the hash of validation/known-red.toml on the fetched main (absent on both counts as equal); a row without the field exempts nothing.

# Acceptance Criteria

- A row labelled from a list that is not main's (a different file, or one from $GATE_KNOWN_RED) exempts nothing; tests cover both.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb, a follow-up of #2536; the number is from coordb.

[spacecraft-preview] Gate half: rows record known_red_list_blob from exact bytes read, none absent. Landing helper exemption remains, open.
