---
title: 'search-tall-card-phone-author-top-edge: the R4 walk grows a far card standing across the list top edge on the phone with Mine, using a card tall enough to pass under the chip panel'
status: open
priority: 2
issue_type: task
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T13:57:00-05:00
updated_at: 2026-11-29T13:57:00-05:00
---

# Description

`#2507` made the R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`, `#2426`) grow a far search card standing across the list's top edge, and assert that the grown hit holds within 0.5 px and that the card is the scroll keeper's anchor at the tap. It does this in the links scene and in the author scene (Mine).

One case is not covered: the phone with Mine.
- At 412x915 by touch, the search bar floats over the list. With Mine chosen, its chip panel reaches about 204 px down.
- So no far card of the fixture's height can stand across the list's top edge with its seam in view: the seam is under the panel.
- For that case the scene grows a far card whose seam is in view instead (liaison 1237). It keeps the keeper-anchor check only for the top-edge cases.
- So, on the phone with Mine, a growth across the top edge, the case where `#2507`'s bug moved the list, is not walked.

# Design

- Give the author scene a far card tall enough that it can stand across the list's top edge while its own seam is below the chip panel and on screen. That means a long message among the owner's far hits in the fixture, taller than the panel's reach plus the seam.
- On the phone with Mine, grow that card at the top edge through `#2538`'s coordinate tap, as the desk profiles do. Assert what the links and author scenes assert there: the grown hit holds its card's top within 0.5 px (rule 370), and the card is the scroll keeper's anchor at the tap.
- It may fold into `#2502`'s walk work (the same walk and fixture), so it waits for `#2502`.

# Acceptance Criteria

- On the phone with Mine, the R4 walk grows a far card that stands across the list's top edge with its seam in view below the chip panel. It asserts the hit holds within 0.5 px and that the card is the keeper's anchor at the tap.
- The scene fails on a page with `#2507`'s top-edge bug: the scroll keeper re-finding a hidden row by id and measuring its zero box.
- The desk and desk2 profiles and the links scene keep their checks unchanged.

# Notes

Filed by cl-loading at coordb's request, 2026-11-29 ~2:00 PM ET. The number was reserved by coordb on 2026-11-28 in `#2507`'s follow-ups and named in `#2502`'s notes. Its issue file was never written, the dropped-draft pattern; this files it. It waits for `#2502`, and may fold into its walk work.

Related: `#2507`, `#2502`, `#2426` (R4), `#2538`.
