---
title: 'wrkslots-eden-remove-never-used: there is no supported way to remove a never-used Eden slot without the general remove and finish verbs'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- eden
created_at: 2026-11-30T20:23:00-05:00
updated_at: 2026-11-30T20:23:00-05:00
---

# Description

From the same report as #2606 (the lead coordinator, 2026-11-30): an Eden slot that was created but never used can only be removed through the general `remove` and `finish` verbs. Those verbs carry the full lifecycle checks of a slot that held work, and that is more than a slot that never held anything needs.

# Design

- A supported path for removing a never-used Eden slot. One way: "never used" is proven, not assumed, for example no commits beyond its base, no uncommitted files, and no recorded agent turns.
- It unmounts the Eden checkouts and removes the slot's Eden client, then removes the slot.
- It refuses by name whenever "never used" cannot be proven, and points to the general verbs.

# Acceptance Criteria

- A test: a freshly created, never-used Eden slot is removed by the new path, with its mounts and client gone.
- A slot with any work is refused, with a message naming what it found.
- No repository-wide prune on this path.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the lead coordinator's report; the number is from coordb. Unassigned (fresh lane). Related: #2606.
