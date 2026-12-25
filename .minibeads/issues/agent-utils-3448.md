---
title: 'reader-bar-view-buttons: the document jumps leave with the reader, Pace shrinks beside Read, and the hamburger keeps its folding actions together'
status: open
priority: 0
issue_type: bug
assignee: mu-readerbar
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-25T12:49:17+00:00
updated_at: 2026-12-25T12:49:17+00:00
---

# Description

[galaxy-preview mu-readerbar] The owner asked for this at priority 0, in these words: "Wait what do the discussion button and mentions button next to pacing do for the channel view!?  I forgot and can't figure it out from clicking then now. I think it's about time that pacing shrink to make room for other buttons in the reader bar btc bc pacing doesn't need to be big like the read button. The hamburger menu doesn't group expand and collapse messages near each other which seems weird to me."

The two buttons don't belong to Channel at all. They're the open document's jumps from #2006 vibe-talk-documents-react: Mention goes to the message that mentioned the document last, and Discussion goes to its discussion root or, under the other React policy, that mention's thread. The Documents view shows them when a document opens and hides them only when it returns to its own list, so switching views takes them along. Reproduced against the real server on a fresh main checkout, they stay visible in Channel and in Voice on a phone and a desk alike. In Voice, Pace and Read hide correctly while the jumps stay beside Talk, which is the clearest sign that nobody owns their visibility by view.

Clicking one doesn't explain it either. Where there's no mention or no discussion root, the only feedback is a transient status line, and React already learned that lesson under #2864 vibe-talk-react-keeps-reading: the status line takes itself away, so the panel that stays is where a refusal belongs. The visible words are also shorter than the accessible ones, so a reader who can see the button gets less than one who can't.

Pace really is as big as Read. With a document open on a 375px phone, both tiles measured 104.3px, because the tile gives each of them an equal share of what's left. On a desk they measured 77.9px and 80.3px. Pace opens a popover a reader adjusts rarely, while Read is the reason the row exists.

The hamburger has two faults, and the second one would undo a fix for the first. In the markup, Summaries stands between Collapse all and Fold read, so a phone shows Expand all, Summaries, Fold read. On a desk, toolbar promotion (#1470 toolbar-dynamic-promotion) makes it worse: each demoted item looks for the sibling it had at startup, that sibling has usually moved too, and Expand and Collapse get appended after the menu's empty line. Measured after one demotion, the menu read summarise, discuss-menu-open, todo-filter, reader-box, docs-show-hidden, action-menu-empty, expand-all, collapse-all. A markup reorder alone wouldn't survive the first resize.

# Design

One function owns the jumps' visibility, and it's the one that already decides the rest of the control pane on every view switch and every document level change. The jumps stand only while Documents is on screen with a document open and no call has taken the pane. The Documents view stops writing that state itself, because two owners are how the pane and its buttons came to disagree.

The first button says Last mention where the reader can see it, and both buttons keep their full tooltip and screen-reader names (R4 in `vibe-talk/docs/ui-rules.md`: a short verb phrase, never prose in a control). A jump with nowhere to go looks that way before it's pressed, and pressing it says why in the error panel rather than the status line. A missing discussion root offers the jump that does exist, so the refusal isn't a dead end. Going Back to an earlier document re-reads that document's mentions too, since the chain used to keep the row of the document being left. A document the list hasn't drawn takes its row from the document answer itself, which is the case a cold review blocked the first tip on: a reload, a deep link and a channel link on a first visit all left the row null, an old document sits outside the list's newest-100 window anyway, and null isn't the same fact as no mention. That answer stays unscoped and is the one source of mentions — the list row contributes only the name it drew, since half the mentions standing through a terminal failure is worse than none — because a return can adopt another channel behind an open reader nobody re-reads; #3417's scope filters the mentions at use time, every scope change re-draws the jumps, and a terminal load failure ends the loading rather than leaving the jumps live forever.

Pace takes the tile's narrow column instead of an equal share, which is what makes room for the jumps' longer word and for Stop beside Read. Read keeps the right edge and everything the room gives it (R3: one primary button, the rest quieter; R9: every target still at least 48px where the tile can pay for it). On a desk, Pace becomes compact and Read keeps a real minimum, so the two don't read as equals there either.

The hamburger gets a canonical order that promotion restores whenever it moves anything: Expand all, Collapse all and Fold read together, then Summaries, Discuss, the Reader box, Show hidden and the empty line. They also promote as one slot, because room for Fold read alone used to put it on the desk's bar while Expand all stayed in the hamburger — the stills caught that split after the ordering fix alone looked green. The markup says the same thing, so the menu is right before any script runs and right again after a resize. Promotion only reorders when the order actually differs, so a redraw can't take the focus off an item the reader is standing on.

# Acceptance Criteria

- Mention and Discussion appear only with a document open in Documents. Switching to Channel, Voice or Transcripts and back, opening and closing a document, and a jump that lands in Channel all leave each view with exactly its own buttons.
- The visible labels say what the buttons do, a target that's present jumps and lands, and a target that's absent is marked before the press and explained in the panel that stays after it. A missing discussion root offers the last mention instead.
- Pace is clearly smaller than Read on a phone and a desk, measured in the plain channel row, with a document open, and with Stop shown. Every control keeps its word and a usable target, and nothing spills or overlaps at the walked 375px or at 360 by the grid arithmetic. Below about 349px with the jumps and Stop shown, Read's share drops under 48px; no tested phone goes below 360, so this change doesn't claim those widths.
- Expand all, Collapse all and Fold read stand together in the hamburger the reader actually sees, in the markup, on a phone, and after promotion has promoted and demoted every candidate. Discuss stays pinned to the bar.
- Phone and desktop stills in both themes show the changed surfaces, with a BUILD stamp naming the exact commit and page build (R16), and the packet says what stills can't prove (R17).

# Notes

Deploy stays behind the lead's instance call. This lane delivers the change, its evidence and a packet for the one admitted exact gate; it doesn't farm the same tree first, build anything on another host, or touch a live config or service.
