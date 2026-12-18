---
title: 'dagrun-offline-partitioner: coverage first, fused always'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-18T12:18:43.662413+00:00
updated_at: 2026-12-18T12:18:43.662413+00:00
---

# Description

[galaxy mu-shadow] This is the offline slice of #3114. Coverage reads spool plans, journals and profiles and names what isn't there, because plans carry steps and phases without edges and the spool hasn't seen a gate-exclusive phase yet.

# Design

- The model takes the graph explicitly and list-schedules each assignment, so a job runs one step at a time under transfer cost.
- One fused job is always a candidate. An unmeasured step scores nothing, and an unknown transfer leaves only the fused candidate.

# Acceptance Criteria

- Fixtures prove split can win, expensive transfer keeps fused, and missing evidence stays missing. No live job or credit.
