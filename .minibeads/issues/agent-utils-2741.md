---
title: 'agentctl-tabs-dry-run-preview-wording: tabs --dry-run lists closes after an assumed grace as if they were apply verdicts'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- herdr
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`agentctl tabs --dry-run` assumes every grace period has elapsed and lists `CloseTab` and `ClosePane` in `would_do`, the same as apply verdicts. The assumption is made in `restore.rs`. A just-created seat showed as `orphan tab, no live pane`, which nearly led a person to close a live seat by hand.

# Design

- Label assumed closes as previews: `preview: would close after grace`, with the grace remaining when known.
- Keep them out of `would_do`, or in a separate `preview_after_grace` list.
- Say `grace_assumed` in each row.
- Apply is unchanged: #1918's clocks and the close-time re-list still decide.

# Acceptance Criteria

- A dry run with a seat still in its grace lists the close as a preview, not in `would_do`, with `grace_assumed` set.
- Apply behaves exactly as before.
- A test covers both.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Small. Raised by the other team's lead. Related: #1918.
