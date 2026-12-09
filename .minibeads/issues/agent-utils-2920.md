---
title: 'vibe-talk-thread-selected-mark: a selected thread in All shows a floating "Thread selected: name ×" mark until it is let go'
status: closed
priority: 1
issue_type: feature
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-07T16:25:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

The first follow-up to `#2885 vibe-talk-dim-follows-read-state`. Coordb's liaison (2182) approved the mark, "Thread selected: <name> ×", where the × clears the selection, styled like `#890`'s linked note.

A thread selected in All (`#299 all-thread-strip`: a click on a row's thread strip, or `t`) stays selected per channel until Esc, `t` or another strip press. Nothing on screen says so except the strips' colours and a status line that fades. A selection left on is how the owner came to read the receding of the other rows as a read-state bug (`#2885`). So while a thread is selected in All, a mark says which thread is selected, stays in sight wherever the reader is in the list, and offers the way to let it go.

The mark was not put in `#2885` because `#890`'s placement does not carry over. The linked note sits inside its row. A note inserted into a row changes that row's height and moves every row below it, which breaks `#299`'s rule that selecting a thread changes amounts only and moves nothing. `tests/all_thread_strip_browser.py` checks that rule: no row may move by 0.5 px, and the list may not scroll, when a thread is selected. The mark therefore floats.

# Design

- Placement: one more member of the floating chips row, `#scroll-tools`. That row is a sibling of the scroll area, absolutely positioned over the bottom of the list. The mark goes after the ways back (Newest, Bookmark, Unread, Reading, Draft, Back to reply) and before the Undo chips. Like every chip but the jump to the newest message, it stands at the row's right end. On a narrow phone, `wrap-reverse` raises it a line instead of covering the jump. It takes no room inside the list: no row changes size or place when it comes or goes.
- Design v2, from the liaison's `#2885` still review (2200): on the phone, the floating status pill ("Thread selected: … Esc clears it.") and the Newest chip sit over row text. `#2920` fixes the pill, adds nothing to the chips, and proves it by geometry and stills:
  1. The pill: the selection's words, and "Thread selection cleared.", are announced but not floated (`setStatus(words, { float: false })`, the idiom of `#1862`, `#2350` and `#2365`). The mark says the same thing and stays, so a floating copy over the rows for six seconds is redundant. Screen readers still hear both, because the status line remains a live region.
  2. No added line: on a narrow row (the `scroll-tools` container under 30rem, the query the Undo chip uses, which covers every phone), the mark draws compact: a dot in the thread's colour, "Thread" and the ×. Its whole "Thread selected: <name>" stays its tooltip and accessible name (R4, R5, R6). At 412 px, Newest, Bookmark and the compact mark fit one line together, so selecting a thread mid-list never makes the chips row taller and never covers more of the list than the row already did. The browser walk measures the row's height with and without the mark and requires them equal while Newest is up.
  3. Clearance: the mark is inside `#scroll-tools`, so its height is part of the measured `--scroll-tools-clearance`. At the list's end, the room between the last message and the channel box (`#channel-composer`'s top margin, which equals the clearance) holds the mark. The walk checks this at 412x915 and at 1280x800: at the end, with the thread selected, no row's box meets any chip's box or the mark's.
  4. Stills are taken at rest at the list's end, where the clearance applies. With the thread selected there, no row text is under any chip or the mark at either size, in light and dark. Mid-list, rows still pass under the floating chips as the list scrolls, as they have since `#207` (Material 3's floating-action pattern: clear room at the end, overlap while scrolling). Removing that overlap means the list's visible area ending above the chips (the scroll area's foot inset by the clearance, with `#2424`-style holds as chips come and go). That changes the chips architecture of `#207`, `#245`, `#280`, `#433`, `#1711` and `#2424` and the browser walks that measure chips against the list, so it is proposed as its own follow-up, not part of `#2920`.
- The room it does take is the chips row's, by the established rule (`--scroll-tools-clearance`, measured by the row's ResizeObserver; `#280`, `#2424`). If another chip already holds the row's line (with the reader mid-list, Newest is up), the mark rides that line and nothing changes. If the row was empty (the reader at the foot, no chip up), the mark opens it as any first chip does. The list's foot room grows by the row, and a reader at the foot stays at the foot (`chipsFollowFoot`), the newest row whole above the chips. That is the same as an Undo chip arriving after a Done.
- Content (wide rows; compact on a phone, as above): the words "Thread selected: " and the thread's name (`threadName(knownThreadChoice(id))`, the name the status line already uses), then a × button. One line. The name ellipsizes at about 14em, as the Undo chip's name does (`#245`), and the whole name is the words' tooltip and part of the mark's accessible name (R6, R7).
- Look: `#890`'s linked note, an accent pill (`background: var(--accent)`, `color: var(--on-accent)`, 600 weight, `border-radius: 999px`), with the chips row's shadow, in light and dark. The × uses the page's one dismiss glyph (R8) and has a hit area of at least 48 by 48 px, drawn beyond the visible pill so the pill keeps a chip's height (R9).
- × and accessibility: the × is a `button` with `aria-label` and `title` "Clear the thread selection". Pressing it lets go as Esc does (`clearAllThreadFocus`, which also announces "Thread selection cleared.", not floated), and focus moves to the list (`#scroll-area`) so a keyboard reader is not dropped onto the page body. The mark is a `role="group"` named "Thread selected: <name>". It is no live region, because the status line already announces both the selection and the letting go.
- When it shows: exactly when `paintAllThreadFocus` draws a selection, which is All in the left column, with the selected thread's rows held. It goes when the selection is let go, when the view leaves All (the selection is kept), when the thread's last row goes from the store, and on another channel. It comes back with Back to All. Moving the selection to another thread changes the name. While a phone's keyboard is open it is hidden with the jump chips (`19-control-pane.css`, the keyboard-open rule). While a read plays on a phone it is hidden with every chip but Reading (`15-dock.css`). With Discuss docked it rides the moved row.
- Code: the element in `web/voice.html` inside `#scroll-tools`, typed in `web/src/view/dom/ids.ts`. It is drawn by `paintAllThreadFocus` in `web/src/view/channel/threadstrip.ts`, through `leftEl`, since the selection is the left column's only. Its rules sit in the `#299` block of `web/styles/voice/20-desktop-regime.css`, beside the `.linked-marker` look it reuses (R15: an existing surface, a chip in the accent of the linked note, no new surface).
- Tests:
  - `tests/js/page/threads.mjs`, fake DOM. Selecting a thread in All shows the mark with the thread's name. The × lets go (no `data-focus-thread`, mark hidden, focus on the list). Esc and `t` hide the mark. Leaving All hides it and Back shows it again. The × carries its label and title. The markup keeps `jump-newest` first in the row and the mark hidden by default. The CSS test pins the accent look, the 48 px hit area, the ellipsis and the keyboard-open rule.
  - `tests/all_thread_strip_browser.py`, in real Chromium at 1280x800 and 412x915, dark and light. Selecting a thread raises no floating status pill (the line is announced, `data-idle`). Mid-list with Newest up, the chips row is no taller with the mark than without it. At the list's end with the thread selected, no row's box meets any chip's box or the mark's (geometry, beside the stills). The existing no-movement check stays as it is (no row moves by 0.5 px and the list does not scroll when a thread is selected mid-list), now with the mark up. The mark is checked to be inside the window, inside the chips row, clear of Newest, and to carry the name. The × is checked for a hit box of at least 48 by 48 px. A press on the × (a tap on the phone) lets go and hides the mark. At the foot, selecting a thread keeps the newest row whole above the chips. The read-state walk's stills (All with the thread selected) show the mark.
- Bookings: every run is under 2e9 (the page build, the two browser walks, the six voice_page shards, page_build, typecheck), with the start line checked before each. coordb's async path-selected gate after the land is about 5.5e9.

# Acceptance Criteria

- Selecting a thread raises no floating status pill over the rows. On a phone, the mark never adds a line to the chips row. At the list's end, the clearance covers the mark at 412x915 and 1280x800: no row's text is under any chip or the mark, by geometry and in the stills.
- With a thread selected in All, the mark "Thread selected: <name> ×" (compact on a phone) is in sight wherever the reader is in the list, at 1280x800 and 412x915, in light and dark. The × (hit area at least 48 by 48 px) lets go of the selection, and the mark goes with it.
- `#299`'s no-movement check stays green with the mark up. At the foot, the newest row stays whole above the chips.
- The page tests and the browser walk above pass. `make -C vibe-talk typecheck` exits 0. Stills of the matrix (R16: light/dark, phone/desktop, keyboard open/closed, Discuss open) and an advisory design review are filed as file paths. What stills cannot show (focus after the ×, the status line's words) is covered by the tests (R17).

# Notes

Filed 2026-12-07 for coordb (P1 owner-UI follow-up to `#2885`, approved in liaison 2182). The number was reserved by coordb. Implementation is a separate task after `#2885` lands. Build and test runs wait for coordb's STEP.

Number provenance: bringup-449 briefly took #2920 and was renumbered to `#2928`; coordinator@devbig449 filed a reserved-number stub for this issue on main (`fc1bfd51f`, from the devbig014 reserved-number list, `issue-numbers.txt`). This file, with design v2, supersedes that stub.

Related: `#2885 vibe-talk-dim-follows-read-state`, `#299 all-thread-strip`, `#890 voice-page-linked-highlight`, `#245 done-feedback` (the named Undo chip's ellipsis), `#207 scrollback-jump` (the chips row), `#2424` (the row's room).

Resolution (2026-12-09 close pass): `2a231a7a47` — a selected thread in All shows a floating selected mark until it is let go (plus lane, overhang and keyboard fix-forwards). Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
