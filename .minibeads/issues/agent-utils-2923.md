---
title: 'agentctl-team-mode-hierarchy-health: an opinionated per-registry team mode with hierarchy, daily reports and batched health checks'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner request, 2026-12-07. This replaces an earlier research-only lane.

An opinionated, per-registry "team mode" in agentctl:

- a `reports_to` tree field and an `agentctl tree` view;
- `agentctl report write NAME ...`: a daily machine-readable row per direct report (name, goal and issues, state productive, blocked-on-whom, idle, or dead, hand-filled deliverables, next step) in `REGISTRY/reports/<date>/`;
- an hourly batched health duty in agentctl watch, silent when fine;
- the owner-facing bridge and the coordinator as two roles in a record field (who-am-i), with no enforcement;
- a cap of 5 direct reports with a warning, with one-off individual contributors under a "misc" lieutenant;
- an orphan ping, at most once a day per orphan, and an orphan is never closed silently;
- coordinator-skill fragments: plain language, and push back on unexplained reports.

Advisory and fail-open throughout. Not v1: message budgets, decision rights.

Design doc first, with a comparison against public prior art (Gas Town and Orc) as an appendix.

Design question (from local code, not part of the source scope above): agentctl already has a `managed_by` field and an `agentctl tree` view built on it, plus a designated coordinator. The design must reconcile the proposed `reports_to` tree, roles, and cap with that existing `managed_by` tree, rather than adding a second hierarchy beside it.

Related, not duplicates: #1904 agentctl-send-to-manager-and-children (closed), #506 agent-queue (closed), #2807 agentctl-tabs-orphan-closes-live-seats (closed).

# Acceptance Criteria

- A design doc is written first, with the public prior-art comparison as an appendix, and it reconciles the proposal with the existing `managed_by` tree as a design question.
- A test covers each named behaviour: the tree field and view, the daily machine-readable report row per direct report in `REGISTRY/reports/<date>/`, the hourly batched health duty silent when fine, the two role values with no enforcement, the 5-report cap warning, and the orphan ping at most once a day per orphan with no silent close.
- The coordinator-skill fragments cover plain language and pushing back on unexplained reports.
- Team mode stays advisory and fail-open, and message budgets and decision rights stay out of v1.

# Notes

## Residue (2026-12-17 reconciliation)

Team mode hasn't been built, and the two pieces that landed elsewhere
aren't the shapes asked for here. #3015 caps direct reports at 8 by default
and refuses starts past it, where this issue wanted a warning at 5 and
advisory behaviour throughout; #3100's hourly sweep detects rescue
candidates rather than giving the coordinator a batched team health check.
Still missing entirely: the design doc with its Gas Town/Orc appendix and
the `managed_by` reconciliation (settled in practice, never written down),
`report write` and daily rows in `REGISTRY/reports/<date>/`, the two role
values, the "misc" lieutenant, the once-a-day orphan ping, and the
coordinator-skill fragments on plain language and unexplained reports.
