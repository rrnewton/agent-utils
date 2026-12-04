---
title: 'wrkslots-handoff-coordinator-authorization: handoff adoption accepts a lane''s own pid as the coordinator, so the check carries no coordinator intent'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- security
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`read-handoff` and `supersede-handoff` require the coordinator's pid to be in the caller's process ancestry. A lane started by agentctl is not a descendant of its coordinator. So a lane adopting an authorized handoff passes its own pid as the coordinator, which satisfies the check without carrying the coordinator's intent.

# Design

- Add an authorization the coordinator issues and a lane can present. For example, a grant the coordinator creates, bound to the slot, its generation and the receiving agent, stored owner-only and consumed once.
- `read-handoff` and `supersede-handoff` accept either a coordinator pid proven to be the registry's coordinator, or a valid grant.

# Acceptance Criteria

- A lane outside the coordinator's ancestry adopts a handoff with a valid grant, and is refused without one, including when it passes its own pid as the coordinator.
- A grant for another slot, generation or agent is refused, and a used grant cannot be reused.
- New persisted state follows the reader-skew rule (new files, not new fields in existing records).

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Raised by the other team's lead.
