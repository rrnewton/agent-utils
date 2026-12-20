---
title: 'agentctl-muse-collapsed-rule: a ctrl+o label in the editor rule reads finished Muse lanes as working'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-20T13:00:00+00:00
updated_at: 2026-12-20T13:00:00+00:00
---

# Description

Collapsed output decorates Muse's top editor rule with `ctrl+o to expand`. The divider predicate required pure rule glyphs, so no composer frame existed and status fell through to working while Herdr said done. Pending prompts couldn't drain, and urgent correctly found no turn to interrupt.
