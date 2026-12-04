---
title: 'vibe-talk-dealt-with-toast-covers-text: the dealt-with toast covers message text'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- page
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

The `marked as dealt with` toast covers message text in several walk stills, both on main and after #2632's change (2026-12-03).

# Design

- The toast never covers message text: change its placement or offset, or dismiss it.
- Small page change.

# Acceptance Criteria

- In the walk stills (phone and desktop, light and dark), the toast covers no message text.
- The page tests pass, and existing toast behaviour is otherwise unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. Related: #2632.
