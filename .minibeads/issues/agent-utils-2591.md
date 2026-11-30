---
title: 'newest-unislandable-seam-loads-older: the seam below the newest far card that cannot be an island could load the window''s next older page'
status: open
priority: 3
issue_type: feature
assignee: unassigned
labels:
- vibe-talk
created_at: 2026-11-30T04:41:00-05:00
updated_at: 2026-11-30T04:41:00-05:00
---

# Description

`#2503` gives a far search card that cannot stand as an island a passive seam. These are:
- a far thread reply in Main with "in threads" on;
- any far card on a provider without threads.

The passive seam is a muted line that says the stretch below the card is not loaded, with no tap. That keeps R4's claim (a far card never stands on the held rows as if the stretch between were loaded). It does not let the reader load the stretch from there.

The liaison's option C, set aside as a follow-up on 2026-11-30 (1324): the seam below the NEWEST such card could load the window's next older page instead. That is the list's own older read, the one the "Older messages" step makes, so its tap fills the stretch from the reader's side with the same meaning as every other seam.

# Design

- Only the newest non-islandable far card's seam, the one between it and the held rows, becomes a control.
- A tap reads the next older page under the window, the list's own cursor, as the step back does. The search's filter judges what lands, and the reader's row holds (rule 370).
- Once the stretch reaches the card, the card stands inside what the view holds and needs no seam.
- During a search the step back is the bounded "Search before" walk (`#262`). Decide whether the tap reads one page, or starts that walk.
- A non-islandable card between two far cards keeps its passive seam: there is no held edge to read from.

# Acceptance Criteria

- In Main with "in threads" on, a tap on the seam below the newest far reply reads one older page under the window. The rows it brings pass the filter like every other row, and the reader moves at most 0.5 px.
- The same on a provider without threads.
- A walk checks both cases and fails on the passive seam of `#2503`.

# Notes

Numbered by coordb on 2026-11-30 (liaison 1324: `#2503` takes option A, the passive seam; option C is filed as this follow-up only, not started). Filed by cl-loading (issue file only).

Related: `#2503`, `#2426` (R4), `#2551` (the island seam's fill toward the reader).
