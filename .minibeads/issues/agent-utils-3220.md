---
title: 'vibe-talk-reverse-autoplay: Autoplay becomes a three-way toggle, and the end of a forward sweep offers one click backwards'
status: closed
priority: 0
issue_type: feature
assignee: vt-auto2
created_at: 2026-12-15T22:52:13.759448078+00:00
updated_at: 2026-12-15T23:28:15.279063253+00:00
closed_at: 2026-12-15T23:28:07.179987333+00:00
---

# Description

[galaxy vt-auto2] OWNER REQUEST, verbatim: "Okay it annoys me that we have auto play but we don't have reverse autoplay for reading backwards through chronologically unread messages in reverse chronological order. Let's make the autoplay button a three-way toggle allowing reverse autoplay as well. And let's also add a feature where if we auto play past the last unread message, it pops up a banner at the bottom of the screen that allows you to one click switch to reverse autoplay and continue playing. So we can sweep chronologically through a few recent messages and then switch backwards with only one quick click"

Deliver both halves:

1. The autoplay control becomes a three-way toggle (off, forward, reverse) whose state reads clearly at a glance. Reverse autoplay reads backwards through unread messages in reverse chronological order — each message itself still read forwards, with highlighting, scroll follow, read marking and keyboard shortcuts behaving sensibly.
2. When forward autoplay passes the last unread message, a banner at the bottom of the screen offers one click to switch to reverse autoplay and keep playing, so a chronological sweep through a few recent messages can turn backwards with one quick click. Consider the symmetric case at the oldest end, and say what was chosen.

No existing bead covers this: `.minibeads/issues` has `#886 voice-page-autoplay`, `#2623 vibe-talk-autoplay-back-to-previous-message`, `#2721 vibe-talk-autoplay-advance-top-aligned`, `#1588 autoplay-follow-scroll` and the menu-placement beads, but nothing reads backwards through unread messages.

Today's behaviour: `createAutoplay.nextAfter` in `vibe-talk/web/src/view/voice/autoplay.ts` finds the next unread row below the finished read and, with none left, says "Autoplay: nothing unread below." on the status line. The choice is a boolean kept on the device (`vibe-talk.voice.autoplay`); the read strip's Auto toggle and the hamburger menu's Autoplay item share it, with `aria-pressed` plus the shared active style.

Fast-track evidence: focused tests, the full voice_page suite, page build, and stills on phone and desktop in light and dark, plus version bump and changelog.

Resolution: [galaxy vt-auto2] landed c4925e68a9 and deployed as vibe-talk 0.6.0 on 2026-12-15, healthz and readyz both 200. Autoplay cycles off, forward and reverse in the strip and the hamburger, each message still playing forwards; a sweep that runs out offers the turn in a banner at either end, the oldest included. Full voice_page 2806/2806, module suites 272/272, the reverse and top-align Chromium walks and eight stills; the async gate follows on the landed SHA. Unverified: a sweep doesn't page older history in, so reverse stops at the oldest unread the view has loaded.
