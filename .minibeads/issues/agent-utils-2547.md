---
title: 'search-chip-panel-taps-through: on the phone the opaque search bucket chip panel passes taps on its empty background to the row it covers, so such a tap can grow a far card the reader cannot see'
status: closed
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-28T23:11:00-05:00
updated_at: 2026-11-29T01:41:00-05:00
closed_at: 2026-11-29T01:41:00-05:00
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

## Resolution

Landed as 2ea352ba on 2026-11-29 ~1:40 AM ET (gate 1795932698809013197-d08b8ee5 on 22eebfc5, owner priority: 245 steps, none red; liaison OK 1246). It took the first design option: the dressed panel takes its own taps (liaison 1237).
- The fix, one stylesheet rule (09-to-do-view.css): `#search-bucket-row:not([hidden]):has(> .search-bucket-chip:not([hidden])) { pointer-events: auto; }`.
  - The row takes the taps on its own background whenever a chip stands, which is exactly when it wears the opaque panel dress. The chips keep their own taps.
  - The bare row keeps 5730d703's `pointer-events: none`. Since `#1899`'s follow-up a row with no chip is not drawn at all, so the "empty while pending" state the old comment guarded no longer stands on screen.
- The test: a new panel-taps scene in the R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`), at 412x915 by touch, 1280x800 and 1920x1080 with two columns:
  - it puts a far card's seam under the chip panel;
  - elementFromPoint at six points of the panel's background (inset corners and side middles, clear of every chip) must return the panel;
  - a tap there over the hidden seam must ask no growth read, write no scrollTop, choose nothing, and leave the card a card;
  - the Threads chip must still turn off and back on.
  On main's page the scene failed on every profile: the background taps landed on the hidden seam's button and on the message rows under the panel.
- The look is unchanged. Of 36 before/after matrix pairs (phone, desk, desk2, light and dark), 24 were pixel-identical. The rest differed only by the search field's caret, a 2 px edge, or (2 phone cells) the list landing about 1 px lower; the panel and the chips were identical.
- Checked alongside, at the liaison's request: the Links category chip row (`#link-kinds`) is see-through (transparent row and buttons; only the pills, drawn by `::before` with no pointer events), and every point across it lands on a kind button, so nothing passes through. `#2495` (the selection chip strip covering the next card's Reply and More buttons) is a different cause, its placement, and went to its own lane.
