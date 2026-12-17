---
title: 'vibe-talk-autoplay-advance-top-aligned: an autoplay advance places the message top at the top of the visible area, never centred'
status: open
priority: 1
issue_type: bug
assignee: mu-autoplaytop
labels:
- vibe-talk
- ui
created_at: 2026-12-02T09:44:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner thread 448 via the liaison 1483 (owner-UI fast track): on Android, with the banner shown, autoplay jumps to the next unread message centred, so the highlighted sentence is off screen.

Today's behaviour, verified on main: an autoplay advance (`createAutoplay.nextAfter` in `vibe-talk/web/src/view/voice/autoplay.ts`) reads the next unread row, and the fresh read start in `vibe-talk/web/src/view/voice/read-aloud.ts` brings its row into view through the follow-scroll, which centres the target in the middle third of the visible list (`followBand`/`followDelta` in `vibe-talk/web/src/view/voice/followscroll.ts`). Centring a message taller than the viewport puts its top above the visible area; with the banner shown the first highlighted sentence stands off screen entirely, and the reader hears a sentence they cannot see.

# Design

- An autoplay advance places the message top at the top of the visible area — below the header and any banner — never centred. The placement goes through the one shared focus/hold-in-place path (`#2617`'s target landing: the row is opened whole, placed by the caller's one placement, then held where the placement put it); no new scroll path is written, and no caller arms the hold itself. The head geometry is the landing geometry the page already uses: the message's drawn top at the floating clearance over the list head plus the landing gap, with the visible foot cut for the keyboard and a Discuss sheet as landings already cut it.
- During reading, the view keeps following the highlighted sentence so it stays in view (`#1588`), including inside a message taller than the viewport; only the advance's landing changes, from centred to top-aligned. A manual scroll is never fought (`#2589`): the follow's pause on the reader's own scroll and the read-start scroll watch keep their behaviour, and their walks stay green.
- The top-aligned placement arithmetic is pure geometry beside the follow's own, testable without a browser. Any new page constant gets a `TUNING_BANDS` entry in the same commit. UI rules: R12 (never move the row being read), R11 (whole-pixel placement, trace thresholds), R15 (reuse the page's existing surfaces), R16/R17 (screenshot matrix and what stills cannot prove).

# Acceptance Criteria

- A discriminating walk, red on main and green on the fix: a long message taller than the phone viewport, with the banner shown; after the autoplay advance, the first highlighted sentence is in view. Local fixtures and test servers only, never the live page.
- During-reading follow still keeps the highlighted sentence in view in a message taller than the viewport, and a manual scroll during reading is not fought (`#2589`'s walk stays green).
- The screenshot matrix (light/dark, phone/desktop, keyboard open/closed, Discuss open) with a fresh advisory design review over the stills, and BUILD.txt from the exact sha.
- All `tests/js` pass; any new test file is classified in `validation/components.json` before gating.

# Notes

Number pre-assigned by coordb; owner thread 448 via the liaison 1483. Filed by mu-autoplaytop, issue file only; code follows the coordinator's stacking decision.

Related: `#2617 vibe-talk-jump-target-stays-put` (owns the shared target landing this change reuses), `#2623 vibe-talk-autoplay-back-to-previous-message` (waits for `#2617`; same landing order), `#1588` (follow the highlighted sentence), `#2589` (a manual scroll is not fought), ui-rules R11/R12/R15/R16/R17.

## Reconciliation 2026-12-17 — landed for the cloud voice, device voice still centres

This issue was never untouched; only its file was. 71d8567e74 and 35a173cb4d
(2026-12-02) made every autoplay advance land top-aligned through #2617's
target landing, short messages included, with banners counted in the one
head clearance and manual starts unchanged. tests/autoplay_topalign_browser.py
walks the banner plus taller-than-viewport case with a negative control, it
ran green on Dec 3, and c4925e68a9 records it still passing on Dec 15 beside
reverse autoplay.

Residue: the device voice. readAloud sets pendingAdvance, then the
browser-speech branch discards it, and showReadingPosition centres a fitting
row in the middle third as before. The wording doesn't exclude that voice.
The screenshot matrix, advisory design review and BUILD.txt aren't recorded
either. Consuming the advance flag in the device path, with a walk leg for
it, is the substance that's left.
