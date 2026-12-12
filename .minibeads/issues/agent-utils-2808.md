---
title: 'validation-schema-path-selection: a change to a generated schema under validation/schemas selects every validation group'
status: closed
priority: 2
issue_type: bug
labels:
- validation
- test-selection
created_at: 2026-12-05T00:40:00-05:00
updated_at: 2026-12-05T00:40:00-05:00
---

# Description

`scripts/validate.py` classifies every path under `validation/` with the broad rule `("validation/", frozenset(GROUPS))`, which selects every group. The JSON Schemas in `validation/schemas/` are generated from component types and each has one owner. `queue-item.schema.json`, `tombstone.schema.json` and `quarantine-sidecar.schema.json` come from the agent-queue crate and are checked by `scripts/check_agent_queue_schemas.py`. The other schemas belong to wrkslots, wrkviz and local CI hub. So a change that regenerates `validation/schemas/queue-item.schema.json`, as #2804 did, selects vibe-talk, the timeline browser and every Python group, none of which read it. Owner rule 346 asks that test selection run only what a change can affect.

# Design

Add exact rules for the generated schema files, before the broad `validation/` rule. Each rule maps a file to the components that read or generate it: the agent-queue schemas to agent-queue and its readers (agentctl), the wrkslots schemas to wrkslots, the wrkviz schema to wrkviz and the timeline, the local CI hub schema to its owner. Their always-on schema checks keep running. Keep the broad rule for the rest of `validation/` (the DAG files and components.json), which can change any step.

# Acceptance Criteria

- `validate.py --list` for a change to `validation/schemas/queue-item.schema.json` alone selects agent-queue and its readers plus the always-on hygiene group, and no vibe-talk, timeline-browser or unrelated Python group.
- Each schema under `validation/schemas/` has an exact rule. A new schema file there that has no rule still selects everything (fail closed), and the selector self-test says so.
- `validate.py --self-test` covers the new rules.

# Notes

Filed at coordb's request (P2), from #2804's gate selection. The number was pre-assigned.

[spacecraft-preview] Closed: every generated schema has an exact rule and
an owning component (exact files beat the validation directory). The
queue schema selects hygiene plus agentctl and agent-teams, with no
vibe-talk or timeline steps; the wrkviz schema keeps its timeline steps.
A new schema still selects every group. Selector self-test passed.
