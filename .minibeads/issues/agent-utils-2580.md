---
title: 'search-close-phone-foot-gap: closing the search on a phone leaves the reader 229 px short of the foot with nothing typed'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- search
created_at: 2026-11-29T20:30:00-05:00
updated_at: 2026-11-29T20:30:00-05:00
---

# Description

On a phone (412x915, keyboard open), a reader pinned to the foot of a channel who opens the search and closes it again without typing anything ends 229 px short of the foot: the newest row's foot is out of view until they scroll. At a desk the same open-close ends exactly at the foot (gap 0).

Reproduced on the unmodified `#2552` tip aaac34690 (fixture server, 400 messages, 300 loaded, reader parked at the newest rows and scrolled to the foot; `scrollHeight - clientHeight - scrollTop` is the foot gap):

- signed in: gap 0 (scrollTop 34837, height 35603, client 766).
- search opened: gap 0 (scrollTop 34749, height 35664, client 915).
- search closed (the X): gap 229 (scrollTop 34648, height 35643, client 766), and still 229 after 180 quiet frames. During the settle the gap itself grew (189 -> 229), so something lands after the close's own placement.
- the seam count never changed (2 before, during and after): no seam was redrawn, so this is not the `#2463` seam-room path. The client's height dances as the bar opens and closes (766 -> 915 -> 766) and the scroll follows neither the opening nor the closing all the way.

# Design

- The close's place-keeping puts the reader back where the change began, but the bar's own height settle (the search panel's room above the list, the keyboard's band) lands after that write. Follow the foot through the settle when the reader stood pinned to it and nothing was typed, as arrivals do, instead of placing once.
- Measure with the stage the `#2463` follow-newest scenes use: park at the foot, open the search, close it, and read the foot gap once quiet — on a phone with the keyboard open and at a desk.

# Acceptance Criteria

- Phone, keyboard open: open then close the search with nothing typed, reader ending with foot gap at most 1 px and the newest row's foot in view.
- Desk unchanged (gap 0), and typing a search still holds the row being read (`#2463`'s walk).

# Notes

- Found 2026-11-29 while building `#2463` evidence item 3 (its follow-newest scenes): they measure open-and-settle rather than open-and-close for this reason. The same stages on the `#2463` fixed tree show the same 229 px; the fix's anchor change is not involved (it only acts while search words stand, and none were typed here).
