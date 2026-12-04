---
title: 'wrkslots-remove-census-lsof-under-lock: remove''s pre-delete census runs a whole-tree lsof under the registry lock and stalls every lane'
status: open
priority: 2
issue_type: bug
assignee: mu-edenwalk
labels:
- wrkslots
- hot-host
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`remove`'s pre-delete census runs `lsof +D <slot>`, which visits every file, while holding the registry lock. On a large dead slot it spent its whole budget (150 CPU-seconds, 7 minutes of wall time) and refused. Meanwhile every lane's lifecycle commands waited behind the lock. Larger slots are queued for removal.

# Design

- Run the census outside the registry lock once the fence keeps new users out, and re-take the lock only to commit.
- Keep it fail-closed, and re-validate state at commit.
- No `/proc` cwd or fd sweeps.

# Acceptance Criteria

- While a slow census runs (injected), other slots' lifecycle commands proceed, because the registry lock is not held.
- A census that finds a holder still refuses as today.
- The commit re-validates the slot's state and refuses if it changed.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-edenwalk, after #2718 (the same lock-free pattern). Related: #2718, #2065.
