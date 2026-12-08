---
title: 'revive-exited-harness-in-pane: revive a harness that exited inside a surviving pane'
status: open
priority: 2
issue_type: bug
external_ref: gh-354
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #354 (the owner, open). Five agents' harness processes exited inside surviving panes (bare shells remained, records still named pane and session). Restore planned promote and refused each ("pane reports agent None"); revive refused, calling death unverifiable although the pane was present at a bare shell. Only manual retire-dead-native plus start --resume worked.

Triage 2026-12-08: still open. Fence it from the absent #2882 (no such local issue in this slot at filing, so do not assume that scope exists elsewhere) and from open #2662 agentctl-revive-old-generation-pane-not-found, which covers a previous-boot entry without a pane rather than a surviving pane at a bare shell.

# Design

When the recorded pane is alive, shows no harness, and no process owns the recorded session, revive relaunches the harness in that pane with the recorded session instead of refusing. Promote planning treats proven-empty panes as revive targets, not promote refusals.

# Acceptance Criteria

- The five-agent repro revives each agent in its own pane with its own session.
- A pane with a live unrelated process still refuses with the reason named.
- Tests cover exited-harness, live-process, and missing-pane variants.

# Notes

GitHub #354 (the owner, 2026-11-22). Related: GitHub #370 recreated layout, GitHub #333 and GitHub PR #335 recovery reconciler, and #2662 (open).
