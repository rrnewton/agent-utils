---
title: 'vt-drafts-trash: a trashcan on every row of the prior-drafts menu'
status: closed
priority: 0
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-14T14:39:00-05:00
updated_at: 2026-12-14T15:44:53-05:00
closed_at: 2026-12-14T15:44:53-05:00
---

# Description

Owner, 2026-12-14 2:39 PM ET: "please put a little trashcan icon to delete list entries right from that menu... implement, bump version, ship".

# Design

Each row of the prior-drafts menu carries a 48px trashcan, and Delete on a focused row does the same thing. The draft goes from the store and the ledger together, the menu stays open, and an emptied menu shows its empty state.

# Acceptance Criteria

- The trashcan and the Delete key each delete that draft in place, from the store and the ledger.
- The menu stays open across a delete and a reload, and shows an empty state when nothing is left.

# Notes

Restored in tracker bookkeeping: the work shipped under this number but no issue file ever reached main, so this file is written from the shipping commits and the changelog, not from a recovered original. 'created_at' is the owner's ask where that's known and 'closed_at' the last shipping commit. Shipped means code on main; no deploy is claimed here. Shipped in 1223a8d79a (vibe-talk 0.5.5, red browser test first, full suite, layout and screenshots green) and 742fc3ceda (0.5.7) for the unit test; both changelog entries cite this number.
