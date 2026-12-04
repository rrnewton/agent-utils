---
title: 'agentctl-workspace-hygiene: a team''s Herdr workspace keeps the coordinator console first, keeps tab order and holds no stray shells'
status: open
priority: 2
issue_type: feature
assignee: mu-ownerasks
labels:
- agentctl
- herdr
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T21:04:00-05:00
---

# Description

The owner asked that a team's Herdr workspace keep the coordinator's agentctl console visible and first, keep its tab order, and hold no bare shells or old agents. Herdr has no tab move.

# Design

- (a) A sanctioned way to keep or restore order: an upstream Herdr tab move, or agentctl recreating tabs in a declared order.
- (b) A sanctioned doctor sweep. It closes unmanaged tabs (bare shells, old agents) only when they are proven idle and unowned, by the same probe rules as the herdr-run idle sweep, and never a live agent pane.
- Records with a missing pane are retired via #2716 and #2662.

# Acceptance Criteria

- Against a fake Herdr, the declared order is restored.
- An idle unmanaged shell tab is closed, while a live agent pane is never closed.
- A dry run lists what it would do, without doing it.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. An owner request. Related: #2716, #2662.

Staffed 2026-12-03 with mu-ownerasks.
