---
title: 'wrkslots-adopt-refuses-handed-off-record: adopt refuses, by name, a record that already holds a handoff'
status: open
priority: 2
issue_type: bug
assignee: cl-census
labels:
- wrkslots
created_at: 2026-12-01T11:28:00-05:00
updated_at: 2026-12-01T11:28:00-05:00
---

# Description

`wrkslots adopt` accepts a record that already holds a handoff (for example one recorded by `recover-unbound-owner`, or by `write-handoff`). A coordinator who copies an adopt command for such a slot binds itself as the slot's live owner, and the pending removal is then blocked behind a live owner that never meant to work there.

#2645 (wrkslots-slot-created-with-null-owner) stops suggesting adopt for a handed-off record in `status` and `doctor`: its finding says "handoff pending (recorded T): the slot awaits removal" and "do not adopt it". But `adopt` itself still accepts the record.

# Design

- `adopt` refuses a record whose `handoff` is set, before anything is written: `handoff-pending: <slot> holds a handoff recorded at <recorded_at>; adopting it would bind a live owner to a slot that awaits removal. state: nothing was changed. remedy: read it with 'wrkslots read-handoff', then remove the slot`.
- A record without a handoff adopts exactly as before.
- Python and Rust editions alike (the Rust edition has an adopt writer), with the same words.

# Acceptance Criteria

- Python and Rust `adopt` refuse a handed-off record by name and leave the registry and event log unchanged.
- A record without a handoff still adopts in both editions.
- A parity test runs both editions on the same fixture.

# Notes

[opus 5] Filed 2026-12-01 by cl-census at coordb's request: a follow-up from the #2645 review (handoff suppression in the finding; adopt itself should refuse).
