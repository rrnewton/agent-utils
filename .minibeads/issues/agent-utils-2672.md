---
title: 'vibe-talk-reading-note-covers-text: the read-aloud floating note covers the next message card'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-01T08:05:00-05:00
updated_at: 2026-12-01T08:05:00-05:00
---

# Description

[watermelon-full-preview] Owner rule: floating notes may not cover text. The floating "reading from the first message on screen, and it archives when it finishes." note in read-aloud covers the top row of the next message card. Confirmed on main a55440575 and on #2624: stills at ~/agent_scratch/mu-chunknav/main-note-check/shots/12-393-dark-playing.png and 10-phone-375-keyboard-row.png (BUILD.txt beside them) show the pill over the "a short message, one block" card in both a playing dark phone scene and a light phone keyboard scene.

The note is said by vibe-talk/web/src/view/voice/readingacts.ts through `setStatus` on `#status-line` (vibe-talk/web/src/view/shell/notices.ts), which floats over the foot of the list (vibe-talk/web/styles/voice/15-dock.css, on the chips/read-steer clearances in vibe-talk/web/styles/voice/02-body.css). Those clearances reserve room at the list's foot, so they do not keep a card in the middle of the visible list clear of the pill where it floats. Unlike the device-voice confirmations (#1862), this sentence is not marked idle, so it draws over text for its full clock.

# Design

- This note goes through the one shared floating-note placement path designed under #2648 vibe-talk-pill-covers-text-keyboard-up (owner DRY rule: one shared path for placing floating notes, not a per-note special case). No placement code is written for this note alone.
- Under that path a floating note is either announced-not-floated (idle information, the #1862 `data-idle` treatment, announced in the polite live region) or drawn with its measured height reserved at the edge it stands on, so no resting row is under it. Which class this note is in is settled by the shared rule, not by its wording: it tells the reader what a Read press will do, and the lit first row and the reading strip already show that on screen.
- The evidence for this issue is the #2648 evidence: the same matrix and DOM rect checks cover both notes, on the fixed tree and on main (negatives).

# Acceptance Criteria

- With the reading note said (playing and paused read-aloud, phone 375/393/412 and desktop, light and dark, keyboard open and closed), no pixel of the note overlaps any message text, proved by a DOM rect check in the browser walk, not by eye; the same scenes on main show the overlap (negatives).
- The note is still announced to assistive technology, and starting a read from the first message on screen behaves as before.
- One shared placement path with #2648: no per-note placement branch, constant or stylesheet rule added for this note alone.
- Screenshot matrix, BUILD.txt and advisory design review as in #2648; local fixtures only, never the live page or a live-server request.

# Notes

Owner fast track, 2026-12-01. Pre-assigned to mu-pillkb; filed with #2648 as one issue-only commit. Related: #2648 vibe-talk-pill-covers-text-keyboard-up, #1862 vibe-talk-floaters-off-text, #2624 (the read strip, nearby page code). UI rules R10, R11, R16, R17 apply.
