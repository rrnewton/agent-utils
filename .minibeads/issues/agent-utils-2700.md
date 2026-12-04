---
title: 'vibe-talk-pack-still-slide-sampled-per-frame: the pack-still walk calls a real slide a jump when the slide finishes between two sampled frames'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T16:19:00-05:00
updated_at: 2026-12-04T18:44:00-05:00
closed_at: 2026-12-04T18:44:00-05:00
---

# Description

Owner rule 346: no frame-rate or wall-clock result decides a gating verdict. `vibe-talk/tests/pack_still_browser.py` presses a thread card and samples the next card's top once per `requestAnimationFrame` (`WATCH_JS`) until it has come up 20 px, then asserts that at least one sampled frame stood strictly between the start and the end ("the card after it jumped rather than slid"). On a loaded host the page draws few frames: the slide can start and finish between two sampled frames, and a real slide reads as a jump.

Sighting: the gate of #2674's head 1284ee404 (2026-12-01, a change to another walk only): "pack-still-desk-no-preference: the card after it jumped rather than slid: [362.125 x13, 303.13]" (13 frames held through the hold, then the end position); its solo rerun on the same tree was green. The earlier pack-still form (no slide recorded in 900 ms) was fixed under #1765.

# Design

- Judge the slide from the card itself rather than from sampled frames: the next card has a running transition or animation on its position when it starts to move (`element.getAnimations()`, or its computed `transition` on the property that moves), and ends where it should.
- Keep the other frame checks that judge positions the walk can wait for (the held gap, only-up movement, the final position).

# Acceptance Criteria

- The "slid, not jumped" judgement no longer depends on how many frames the page drew.
- The walk passes repeatedly with the host above 75% CPU (runs and load1 in Notes).

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Related: #1765, #2674, owner rule 346.

2026-12-01 (cl-flaketriage): the slide is a Web Animation (web/src/view/channel/packslide.ts `slideIntoPlace`: `item.animate()` with a translateY keyframe held for --pack-gap-hold, then eased home over --pack-slide). Design: the walk keeps the animation it sees on the card after the thread while it watches the frames, then seeks that animation to the middle of its slide (pause, currentTime, measure, finish) and checks the card stood strictly between where it started and where it rests at that moment: a slide, judged from the animation's own timeline, whatever frames the page drew. The same applies to the unpack path's "slide down off the rows" check, which samples frames the same way. The frame checks that judge positions the walk can wait for (the gap held, only-up or only-down motion, the final place) stay.

## Resolution

[claude-opus-5-5, cl-flaketriage] Closed 2026-12-04. Landed on main as 215e035ff with `land-main --replay-base 40fa8bd10`, from the gated 96816532e. Both files are byte-identical to the gated tree. Gate run 1796422779910526883-dbb6226f: pass, 254 steps, nothing failed, incomplete or known-red; `vibe-talk.check.pack-still-browser` passed. The walk now judges each slide from its Web Animation's own timeline: it seeks to mid-slide and requires the card strictly between start and rest, instead of judging from sampled frames. Test only, so there was no deploy.
