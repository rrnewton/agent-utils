---
title: 'far-card-not-islandable-no-seam: far search cards that cannot be islands get no seam and stand directly on the held rows'
status: open
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

R4 claims (a): "a far card never stands on the held rows as if the stretch between were loaded". Since the fix for R4 review f1ec's finding 4 (`olderwalks.ts`, the islandable test), two kinds of far card take no seam at all:
- a far thread reply in Main with "in threads" turned on (off by default in Main);
- any far card on a provider without threads.

Such a card stands directly on the held rows. A far reply that is the newest far card sits directly on the newest window, as if the stretch between were loaded. The old seams did nothing when tapped, so removing them was defensible, but the claim now holds only for cards that can be islands.

# Design

- Give far cards that cannot be islands a passive seam: "Messages not loaded", with no grow button.
- Or record the exception in `#2426`'s R4 requirement.
- The liaison decides which.

# Acceptance Criteria

- No far card stands directly on a held row. A walk checks it for a far thread reply with "in threads" on, and for a provider without threads.
- If the decision is to record the exception instead, `#2426` names it and the walk asserts the exception exactly.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review f1ec, N3 (LOW; confirmed by reading).

Related: `#2426` (R4).
