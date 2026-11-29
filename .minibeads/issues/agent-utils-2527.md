---
title: 'read-start-follow-after-reader-scroll: a reader who scrolls between pressing Read and the first sound is pulled back to the read''s row when it starts'
status: closed
priority: 1
issue_type: bug
assignee: cl-filternote
labels:
- vibe-talk
- read-aloud
- owner-ui
created_at: 2026-11-28T18:37:00-05:00
updated_at: 2026-11-28T21:00:00-05:00
closed_at: 2026-11-28T21:00:00-05:00
---

# Description

Pressing Read on a message starts a fresh read; when its first part is ready and the player starts, `#1588`'s start-follow brings the read's row into the band (`read-aloud.ts`, the fresh-read start: `followReading(row)` when not a document, not a step, jump or recovery restart, and not held). On a slow start (the first part takes a while to arrive, as on a starved host: `#2526`'s repro under a CPU quota) the reader can scroll away in the window between the press and the first sound. When the read then starts, the follow pulls the list back to the row: the reader's own, later act is undone by a page-made move.

The follow already respects a reader's scroll once the read plays (`#1587` autoplay-follow-scroll: the scroll listener notes a scroll that is not the follow's own and pauses following until the highlight is back in the band or another read starts), but that listener acts only while something is playing (`if (!nowPlaying) return;`), so a scroll in the start window is never noted.

Decided by the liaison under the standing rules (1220): the reader's latest act wins (rule 370, as the interrupt-scroll decision did). A READER's scroll in that window cancels the start-follow for that read; the read itself still starts and plays; only the pull-back is dropped, and the reader gets following back with the existing follow control. Only the reader's scrolls count (touch, wheel, keys, the scrollbar), never a page-made move (a redraw's scroll-keeping, a jump, the follow's own scroll).

# Design

- From the press of Read (the fresh read's request) until the read's first sound, note a scroll of the reader's own on `#scroll-area` (the same test the `#1587` listener makes: a landing that is not where a page-made scroll was headed, extended to the input that moved it: touch, wheel, keyboard or the scrollbar), keyed to that read.
- At the fresh read's start, if the reader scrolled in that window, skip `#1588`'s `followReading(row)` and leave following paused as `#1587` does (back with the follow control, or when the highlight returns to the band, or at the next read), so the light advancing does not pull the reader back either.
- A page-made move in the window (the redraw before the start, a jump, scroll-keeping) does not cancel the follow.
- No timer: the cancel is decided by the reader's input and the read's start, not by how long the start took.

# Acceptance Criteria

- A browser walk (fixture server, never the live server) under a starved start (a CPU quota on the browser, as `#2526`'s repro: `systemd-run --user --scope` with `CPUQuota`, or the fixture holding the first part until the walk releases it): the reader scrolls between Read and the first sound; on every frame from the start until the light's next advance the list moves 0 px back toward the read's row; the read still plays (the light lit, sound reported); it fails on main (the yank) and passes with the fix.
- In the same window a page-made move (for example a redraw's scroll-keeping or the follow's own scroll) does NOT cancel the follow: the row is brought into the band as `#1588` does.
- Owner-UI matrix: desk and phone, light and dark, keyboard open and closed, Discuss open, before and after, with BUILD.txt; the advisory design review.

# Notes

- Filed at the coordinator's request (number pre-assigned) after the liaison's decision (1220). Related: `#1587` autoplay-follow-scroll, `#1588` (the start-follow), `#2526` (cl-flaketriage: the starved-start repro; it changes the read-pause-reply walk around the same start-follow window, so changes to that walk go through the coordinator).

## Resolution

Fixed in 0dbaf822 (landed 2026-11-28 8:58 PM ET; gated as 8a1bd1e2, owner priority, full pass). A reader's own scroll between pressing Read and the read's start keeps where they scrolled: the start-follow stands down and following is paused for that read (back when the light is in the band again, at the next read, or with the jump-to-reading chip); the read still starts and plays; a page-made move in that window still gets the start-follow.

- `followscroll.ts`: `createStartScrollWatch()` (opened at the press; the reader's hand on the list: a wheel, a touch drag, a press on the scrollbar, a scroll key outside a text field; then the scroll it makes; closed at the start), `SCROLL_KEYS`, and `FollowPause.pause(id)` / `isPausedFor(id)`. `read-aloud.ts` decides the cancellation BEFORE the start's redraw.
- Root cause of a second, smaller jump the strict walk found (the reader's rows moving 40.8 px toward the read row in 2 runs of 5 on the first cut, 100a1f3b): scrollkeep's `holdingRows` stands down while Read is following (`#1856`, the follow puts the reader back) and asked `readFollowing()`, which ignored the `#1587` follow pause. The start's redraw opens the row being read from collapsed (+40.8 px, above the reader); left unheld for a follow that never came, it moved the reader. Fixed in read-aloud (`readFollowing()` is false while following is paused for the current read); scrollkeep is not edited.
- Also fixed by the same change (no separate issue, coordinator 2026-11-28): the play-time case. Once a reader's scroll had paused following (`#1587`), every redraw of that read was left unheld, so growth above the reader (a row opening, a part arriving) moved them.
- Walk `tests/read_start_follow_browser.py` (dag step `vibe-talk.check.read-start-follow-browser`; every speech prepare held until the walk releases it, so nothing depends on timing): reader by wheel (desk), touch drag (phone) or PageDown (desk): 0 px pull-back on every frame, the row the reader was looking at within 0.5 px, the read plays and the jump-to-reading chip shows while it does; a page-made move still gets the start-follow. Main fails every reader case (613-732 px); the first cut fails 2 of 5 (40.8 px); the fix passes 10 of 10, and 10 of 10 starved (CPUQuota=25%, desk and phone; the phone's reader row at a fixed 0.5 px sub-pixel offset, accepted by the liaison).
- The other read walks (local_read_aloud, read_aloud, read_aloud_blocks, read_aloud_views, read_pause_reply, discuss_readjump) pass with the `readFollowing` change; `thread_reader_follow` (`#1856`'s walk) is disabled in code (`#1903`) and was no evidence either way. Evidence accepted by the liaison (1224, 1230).
