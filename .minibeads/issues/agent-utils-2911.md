---
title: 'workflow-dispatch-queue: queue and reconcile hosted workflow dispatches durably'
status: open
priority: 2
issue_type: feature
external_ref: gh-369
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-369 (open). Hosted workflow dispatch needs capacity-aware queueing: send requests only when the intended runner pool has capacity, persist intent before dispatch, and reconcile the exact workflow run after an ambiguous response or process restart. Queue state and stale entries stay inspectable.

Disposition 2026-12-08: open.

# Design

A durable dispatch queue: journal intent (workflow, ref, correlation id carried in run name or inputs) before sending, capacity-filtered head selection, unique-run recovery by correlation after ambiguous responses, and stale-entry pruning with inspectable state.

# Acceptance Criteria

- No dispatch is sent while the target pool is at capacity.
- A restart after an ambiguous dispatch response reconciles to the exact run, sending no duplicate.
- Queue state lists pending, dispatched and stale entries with reasons.
- Tests cover capacity gating, ambiguous response, restart recovery, and stale pruning.

# Notes

GitHub gh-369 (2026-12-01).
