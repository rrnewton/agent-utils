---
title: 'tab-hygiene-after-refused-restore: reconcile the recreated layout when restore refuses the team'
status: open
priority: 2
issue_type: bug
external_ref: gh-371
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-371 (open). In the December 1 recreation, restore refused all lanes and never reached its tab_hygiene step, leaving tabs out of order with blank shells present. The standing watcher should reconcile canonical tab order and safely clean verified orphan shells after a restart even when team restore remains incomplete, and report workspaces left unprocessed.

Disposition 2026-12-08: open, fenced from #1793 agentctl-workspace-cultivation (the broad cultivation programme) and #1225 workspace-goal-reconciler (repair toward a declared tab goal). This issue is only the refused-restore path: hygiene must still run when restore refuses the team. #2878, the related identity-refusal record, is absent in this slot, so do not assume its scope or slug; confirm where it is filed before depending on it.

# Design

The watcher's hygiene pass runs independently of restore completion: it reconciles order and verified orphans in workspaces whose restore failed, preserves live registered panes, foreground jobs, unsent input and anything unverifiable, and reports unprocessed workspaces with reasons.

# Acceptance Criteria

- After a refused restore, the watcher reconciles order and closes only verified orphan shells.
- Unprocessed workspaces are reported with the reason.
- A test exercises the invariants after a refused restore.

# Notes

GitHub gh-371 (2026-12-01). GitHub tab-management work is also tracked at gh-345.
