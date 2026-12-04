---
title: 'wrkslots-eden-finish-draft-candidates-grow: finish on an Eden validate slot counts every shared-store draft and can never pass'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- eden
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

A follow-up to #2067. `wrkslots finish` on an Eden validate slot whose work had landed refused with rc 3, and kept refusing. It counted 9451 shared-store drafts attributed to no ledger: 9377 that predate the slot, 52 possibly the slot's own, and 22 of other slots. The set grows with other lanes' new drafts (9454 fifteen minutes later).
- `--disown` races with those new drafts.
- `--none-of-these-are-mine` needs a candidate listing that `capture-drafts` never prints.

# Design

- Scope the Eden candidate set to drafts this checkout created or descends from, or to the slot's own commit range.
- Never count drafts that predate the slot.
- `capture-drafts` prints the exact listing that `--none-of-these-are-mine` acts on, with a stable id or epoch, so new foreign drafts cannot slip in.

# Acceptance Criteria

- In a test store with drafts from before the slot, from other slots and from the slot itself, finish counts only the slot's own drafts.
- The listing printed by `capture-drafts` is exactly what `--none-of-these-are-mine` disowns. A draft added after the listing is not included.
- The existing finish tests pass.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Related: #2067.
