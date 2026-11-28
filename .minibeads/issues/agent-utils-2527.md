---
title: 'read-start-follow-after-reader-scroll: a reader who scrolls between pressing Read and the first sound is pulled back to the read''s row when it starts'
status: open
priority: 1
issue_type: bug
assignee: cl-filternote
labels:
- vibe-talk
- read-aloud
- owner-ui
created_at: 2026-11-28T18:37:00-05:00
updated_at: 2026-11-28T18:37:00-05:00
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
