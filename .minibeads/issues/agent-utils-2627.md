---
title: 'vibe-talk-newest-pill-overlaps-filter-pill: on a phone with Discuss open the Newest pill covers the filter pill'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- search
created_at: 2026-11-30T22:23:00-05:00
updated_at: 2026-11-30T22:23:00-05:00
---

# Description

On a phone with the search settled and Discuss open, the floating "Newest" pill lies on top of the search filter pill ("29 in main") and hides part of its text (the pill reads "9 in main"). The targets overlap instead of standing clear of each other. Seen in the `#2463` settled-frame stills (light and dark) wherever the Newest pill is up in that corner; standing page behaviour, not a result of the `#2463` change.

# Design

- Keep the Newest pill clear of the filter sheet when Discuss raises it into that corner (park it below or above the sheet with clear space, or suppress it while the filter card occupies the corner), so both controls stay fully visible and separately tappable (ui-rules R9; the covered text is also silently lost information).

# Acceptance Criteria

- Phone, light and dark, Discuss open with a settled search: the Newest pill and the filter pill are both fully visible with clear space between them.
- The pill still offers the jump to the newest line where it has a corner of its own.

# Notes

- Found by the advisory design review of the `#2463` stills (fresh pass on the rebased build), which filed it against R9 with crops. In frames without Discuss open the pill is not over the chip.
