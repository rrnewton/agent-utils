---
title: 'wrkslots-validate-slot-live-handover: no route hands a validate slot from a live owner to a successor'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

No sanctioned route hands a validate-type slot from a live owner to a successor:
- `supersede-handoff` and `read-handoff` refuse validate slots;
- `transfer-owner` refuses while the owner is alive;
- `release` refuses held slots.

The other team kept a validate slot on a retired lane only to protect it.

# Design

- Allow `write-handoff` and `read-handoff` for validate slots, with the same generation and owner-alive checks as agent slots.
- Or allow a `transfer-owner` path when the current owner consents, with both the owner's and the successor's pids proven.

# Acceptance Criteria

- A validate slot moves from a live owner to a successor through the sanctioned route, with its generation bumped and a journal entry.
- The old owner can no longer act on the slot afterwards.
- Agent-slot handoffs are unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Raised by the other team's lead.
