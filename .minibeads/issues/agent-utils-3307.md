---
title: 'vibe-talk-channel-bars: a read controller collapsed by default, and the bottom bars reorganised'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
- ui
- read-aloud
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-22 11:01 ET, quoted in full in the proposal it produced: "I don't really want to accidentally hit read and have my phone start making sound, so I'd really rather have a read controller interface that is collapsed by default and that I need to explicitly expand. But right now our space usage is weird. We have completely filled up one row of our interface with the settings gear, the channel selector, the thread selector and the toggle between channel and voice mode. But then our big second row has a way bigger than needed Pace button but it also includes the show hide collapse toggle for read messages which is unrelated to voice reading. [...] I don't really want to keep shrinking the channel selector or thread selector to the point that they become useless."

`ai_docs/archived/transient/2026-10-22-channel-bars-layout.md` still says "Nothing here is implemented" and awaits answers. Keyboard hiding (#429) and Pace steppers shipped separately, and #573 later set a playback policy any option must keep, but nobody filed the collapsed read panel and selector reorganisation itself.

# Design

The proposal's five constraints are the contract: read-aloud collapsed behind one small deliberate control, the Show/Fold/Hide read toggle moved out of the voice bar to where the list's reading-state controls live, Pace shrunk or moved inside the expanded panel, channel and thread selectors keeping a usable width, and everything still working when the keyboard hides both rows.

Two months of UI work have landed since the proposal measured the bars, so the first step is to re-measure today's phone and desk layouts and say which of its options still fits, rather than implementing October's screenshots. Bring the owner stills of the leading option on phone and desk, light and dark, and settle the proposal's open questions from those.

# Acceptance Criteria

- Nothing makes sound from a stray tap: read-aloud starts only after an explicit expand, and a browser walk proves the collapsed state carries no live Read target.
- The channel and thread selectors show usable names at phone width, measured rather than eyeballed.
- Keyboard-up, reading, and call states each keep the controls they need, with #573's playback policy intact.
- Stills at phone and desk sizes in both schemes accompany the change.
