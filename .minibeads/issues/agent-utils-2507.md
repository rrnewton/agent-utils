---
title: 'links-hidden-growth-vanishes: a far search card the page filter would hide stood, and growing it moved the rows on screen; far cards now pass the same page filters as held rows'
status: closed
priority: 0
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
- scroll
created_at: 2026-11-28T16:30:00-05:00
updated_at: 2026-11-28T23:57:00-05:00
closed_at: 2026-11-28T23:57:00-05:00
---

# Description

A slice of `#2426` (R4: far search hits stand as islands of one). Under Links, or the author filter on Mine or Theirs, a far search card stood even where its row would be hidden by that filter once loaded.
- A tap on its seam grew the hit. The grown row was then hidden by the filter.
- Across the list's top edge, the scroll keeper re-found that hidden row by id, measured its zero box, and moved the list.
- On R4's page the row below such a card moved 2.98 px (phone, Links) and up to 204.28 px (desk, Mine). That breaks rule 370: a row being read moves at most 0.5 px.
- The bucket chip and the count line also counted hits the filter would hide.

# Design

Liaison 1206:
- A far card passes the same page filters as held rows: Links (a link of a kind not hidden, or a thread holding the link asked for) and the author filter, by one shared rule (`passesPageFilters`). A hit the filter would hide is not drawn: no card, no seam, no count.
- The counts follow the same rule. With Links on, the count line reads the filtered fold, for example "25 found (25 older)" instead of "0 of 50 loaded" (review F6, accepted by the liaison 1222).
- The filter state, including who "me" is (an identities revision), is part of every key that decides cards and counts.
- Guard (a), defence in depth: the scroll keeper never holds a re-found row with no box. It holds the row drawn below it, at that row's own captured top, through every restore path and through the re-placement after a growth.

# Acceptance Criteria

- Under Links or Mine, only the hits the filter passes stand as cards, each with its seam. The chip and the count line say them.
- A growth across the list's top edge holds its hit within 0.5 px.
- The cards and the chip follow the filter both ways.
- Negative controls on main fail at the rule-370 check.

# Notes

Numbered by coordb (2026-11-28); this file is filed and closed together. Follow-ups: #2521 (other channels' quotes and the Transcripts bucket are not filtered), #2522 (only the server judges the words), #2548 (a tall-card phone-author top-edge scene), #2547 (the chip panel passes taps through).

## Resolution

Landed as f46c9b87 on 2026-11-28 ~11:58 PM ET: one commit, gated as 9ce22697 on 563d99a8, with owner priority. The gate ran 257 steps, none red. Its R4 walk held every growth within 0.03-0.16 px, with 0 read-state writes.
- The walk's links and author scenes grow a far card across the list's top edge, asserting it is the scroll keeper's anchor.
  - On the phone with Mine, the bar's chip panel reaches about 204 px down, so no card can stand across the edge with its seam in view. That case grows a card whose seam is in view instead (liaison 1237).
  - Every seam tap goes through `#2538`'s coordinate tap with its still-and-below-the-bar check.
- Negatives on main's page: all 6 profile-and-scene combinations fail at rule 370 (2.98-204.28 px). The unit cases fail on R4's sources. With guard (a) alone, rows held within 0.02-0.28 px.
- Earlier gates (2d0a3fa9, aba81e83) were not landed:
  - 2d0a3fa9: a read-pause red that turned out to be a shared intermittent, `#2534`. A/B under quota: main 9 of 20 red, this head 7 of 20, every red in `#2526`'s form.
  - aba81e83: `#2538`'s walk artifact. The walk stopped before this head's own checks, so it was not waived.
