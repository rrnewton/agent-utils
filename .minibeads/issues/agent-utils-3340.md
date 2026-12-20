---
title: 'ephemeral-agent-slots: provision, collect the outputs, then tear the slot down'
status: open
priority: 1
issue_type: epic
assignee: ephemeral030
labels:
- wrkslots
- agentctl
created_at: 2026-12-20T05:37:23.600514267+00:00
updated_at: 2026-12-20T05:37:23.600514267+00:00
---

# Description

[galaxy-preview ephemeral030] Owner 140. The system should behave like ephemeral cloud infrastructure rather than a box everyone keeps littering. A job's outputs must be explicitly collected and its container doesn't survive the job, and an agent can't run as a farm job, but creating one here and creating one on another machine should still be the same operation.

The design is in `ai_docs/plans/2026-12-19-ephemeral-agent-slots.md`, grounded in what farmd, wrkslots, and agentctl do today rather than in what their guides say. Most of it exists and nobody has connected it. Declared outputs are live in farmd, the host-store plugin and the image LRU are contracts nothing calls, finish refuses loss but keeps its proof on the machine, TTL measures abandonment rather than warmth, and a cloud agent gets a session with every slot field set to None.

Order of work: #3341 slot-output-collection, then #3344 output-removal-gate, #3343 warm-slot-timer, and #3342 remote-worktrees-home. Headless lanes (#3328) sit across all four, since a lane with no slot has no outputs to declare.
