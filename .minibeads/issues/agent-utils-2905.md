---
title: 'wrkslots-selective-cache-prune: fenced per-file cache maintenance in a slot'
status: open
priority: 2
issue_type: feature
external_ref: gh-363
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-363 (open). Operators need to reclaim old Cargo executables and dep-info in a slot while keeping useful caches, honouring protection, queued work, the Cargo profile lock, and live file use. Whole-directory cleanup refusal already exists; this asks for the fenced execution of selective per-file pruning.

Disposition 2026-12-08: open. Crosslink only, do not duplicate: #1029 clean-caches-skip-running-gate (closed), #1042 clean-caches-nested-targets (closed), #1202 clean-caches-single-walk (closed), #1791 wrkslots-clean-caches-report-mutates (closed), and #940 gate-cargo-target-prune (closed) cover whole-cache and gate-artifact cleanup. This issue is the remaining per-file prune inside a slot under wrkslots fences.

# Design

A prune verb that plans per-file deletions under the slot's fences (protection, queue state, profile lock, open-file census), shows the plan, and executes only files still eligible at execution time. Refusals name the fence that blocked each file.

# Acceptance Criteria

- Dry-run plan lists files with the rule that selected each.
- Execution skips files that became protected, queued, locked, or in use after planning.
- Tests cover each fence and the plan/execute race.

# Notes

GitHub gh-363 (2026-12-01).
