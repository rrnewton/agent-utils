---
title: 'agentctl-tabs-dry-run-preview-wording: tabs --dry-run lists closes after an assumed grace as if they were apply verdicts'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- herdr
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-04T16:29:00-05:00
closed_at: 2026-12-04T16:29:00-05:00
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

## Resolution

[claude-opus-5-5, cl-flaketriage] Closed 2026-12-04 at coordb's request. Landed on main as 4f5a5085d (four commits, 56732d27d..4f5a5085d) with `land-main --replay-base 50c0fc2c2`, from the gated tree f3603b4e8. The four landed files (`rs/agentctl/src/tabs.rs`, `rs/agentctl/src/cli.rs`, `rs/agentctl/src/restore.rs`, `py/agentctl/USER_GUIDE.md`) are byte-identical to the gated ones. Gate run 1796417553017946115-bfcc4efb: pass, 66 steps, nothing failed, incomplete or known-red.

`tabs --dry-run` now lists the closes that wait on the label grace as previews, not among the apply verdicts (56732d27d). The review folds follow it (88909e6e9, be76e4aee, 4f5a5085d). The gate and the landing ran on a stand-in lane (cl-gate2741) under the liaison's Muse-outage exception (2026-12-04), with no change to the gated tree.
