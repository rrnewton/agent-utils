---
title: 'search-chip-panel-taps-through: on the phone the opaque search bucket chip panel passes taps on its empty background to the row it covers, so such a tap can grow a far card the reader cannot see'
status: open
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-28T23:11:00-05:00
updated_at: 2026-11-28T23:11:00-05:00
---

# Description

On the phone (412x915 by touch), while a search stands, the bucket chips ("25 in main", "0 in threads", "0 in Transcripts") stand in a panel under the search bar, over the head of the list. The panel looks solid: `.search-bucket-row:not([hidden])` dresses it with the panel's fill, an edge, rounded corners and a shadow (`vibe-talk/web/styles/voice/11-message-text.css`). Its box takes no taps, though: `#search-bucket-row:not([hidden])` sets `pointer-events: none`, and each chip takes its own (`09-to-do-view.css`, both from 5730d703 "pin the search bucket chips under the search bar", 2026-11-19). The rule's own comment gives the reason: "while an answer is pending it stands empty over the head of the list — so the controls under its gaps stay tappable".

So a tap on the panel's empty background, between or around the chips, lands on whatever row the panel covers. Found 2026-11-28 by `#2507`'s R4 walk (author scene, Mine chosen, phone; this tree's page at d917ffeb):
- A far search card (760) stood across the list's top edge, wholly under the panel. Its "Messages not loaded" seam was at y 133-177 CSS px, and the panel's box at 105-204.
- A screenshot shows the card and its seam wholly hidden by the panel: `dbg-edge/before-spot-760.png` in cl-loading's scratch, taken with a scratch copy of the walk.
- `document.elementFromPoint` at the seam button's four inset corners (16,137), (396,137), (16,173), (396,173) and its centre (206,155) returned the seam's button every time, not the panel.
- The walk's old coordinate tap at that centre landed on the seam and grew card 760 by an around read. A reader tapping the panel's empty middle there would grow a card they cannot see. The list then changes under the panel, and a read goes out for it.

`#2538`'s walk fix now refuses any seam tap that does not stand wholly below the bar's foot. That is how this surfaced.

# Design

The liaison ranks it and chooses. The options:
- The panel's dressed box takes the taps on its background (`pointer-events: auto` on the dressed panel) and does nothing with them. Only the bare row, while it stands empty and undressed, lets taps through.
- Or the panel is drawn only as tall as its chips, with no background between them, so what a tap lands on is what the reader sees.

Either way, a tap on what the reader sees as the panel never acts on a row hidden under it. The chips and the bar's controls keep their taps.

# Acceptance Criteria

- On the phone, with the chips panel standing over a far card's seam, a tap on the panel's empty background grows nothing and asks no read. A browser walk checks it by hit-testing and tapping the panel's background over a covered seam.
- The chips still take their own taps, and the controls under the bare row's gaps (while it stands empty) still take theirs.
- The light and dark screenshot matrix for the phone, with the keyboard closed and open, shows the panel unchanged.

# Notes

Filed by cl-loading at coordb's request, 2026-11-28 ~11:15 PM ET; the number is coordb's, and the liaison ranks it.

Related: `#2538` (the walk's tap check that surfaced it), `#2507` (the phone author top-edge case it blocks), `#2426` R4.
