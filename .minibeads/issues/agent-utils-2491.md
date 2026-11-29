---
title: 'agentctl-watch-pane-census-budget-repeat: the watch hygiene pane census keeps hitting its budget (duplicate of #2161)'
status: closed
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
- watch
created_at: 2026-11-28T13:40:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
closed_at: 2026-11-29T00:21:00-05:00
---

# Description

On 2026-11-28 the lead coordinator saw `agentctl watch` report this three times in one day on the host:

    hygiene census: pane census budget reached; unprobed panes were kept, not closed

Nothing is closed when the budget runs out (the census fails safe), but the panes past the budget go unprobed on every run, and the repeated notice hides real problems. The allocation note asked for the census to be spread across passes (resume where the last pass stopped) or for the budget to be sized to the pane count, and for coverage to be reported instead of a repeated problem.

# Design

None here; see #2161.

# Acceptance Criteria

None here; see #2161.

# Notes

The same notice was also reported to the lead coordinator by the consumer on 2026-11-23 and 2026-11-24, and #2222 records it as seen on most passes on busy registries.

## Resolution

Duplicate of #2161 `agentctl-watch-pane-census-budget`, which is still open and already has this design: a rotating cursor so every pane is probed within a bounded number of passes, a per-pass budget sized from the measured probe cost, and coverage reported in place of "budget reached". The 2026-11-28 recurrence is more evidence for #2161; no separate work is tracked under this number.
