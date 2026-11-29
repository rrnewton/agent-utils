---
title: 'read-pause-held-sentence-moves: the read-pause check''s agent walk sometimes finds the lit sentence moved while the read is held, after the reply is sent'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-28T20:32:00-05:00
updated_at: 2026-11-28T20:32:00-05:00
---

# Description

`vibe-talk.check.read-pause-reply-browser`, walk `pause-reply-agent` (`vibe-talk/tests/read_pause_reply_browser.py`, `walk`) does this:
- pauses the agent voice's read in its second block or later, and records the lit sentence (`LIT_JS`, the `read-aloud-sentence` highlight);
- replies to the message and sends;
- then waits, up to the hang backstop, for the lit sentence to equal the recorded one.

Sometimes it never does: "pause-reply-agent: agent: the lit sentence moved while held (held '...')". The walk's other held checks (the steer count, Resume on the button) pass.

Seen:
- gate 1795903469679261295-a720c00e (head 33f283d3, #2473, a walk-only change, so main's page): held 'And the alert we silenced on Friday should be back on.'
- gate 1795913429949668072-24b4d94f (head 2d0a3fa9, #2507), and its solo rerun 1795915420771057524-2a242788: the same sentence.
- once in 3 runs under a CPU quota of 25 per cent of a CPU, of a modified copy of the walk (#2526's first draft, which changed only how the read starts): held 'Somebody please say so here when it is.'
- cl-loading: 5/5 unloaded passes on both main's page and #2507's; its CPU-quota A/B runs are under way.

A different form from #2526 (the quote and React walks' "never reached its second block").

First cause hypothesis (page-side, not yet shown):
- While a read is held, `showReadingSentence` (`vibe-talk/web/src/view/voice/read-aloud.ts`) keeps re-arming itself every `SENTENCE_STEP_MS` (150 ms).
- It picks the lit sentence as a fraction: the audio heard (`readAloudContext.currentTime`, frozen by the pause) over the block's length.
- That length is `max(arrived, chars x perChar)` until the block's audio has all arrived, and the arrived length after that.
- So if the held block was still streaming when it was paused (likely when starved), the audio that arrives during the hold changes the length, and the lit sentence moves with nothing playing.
- Consistent with: only the agent voice (it streams; the device voice does not); never seen unloaded.
- The alternative to rule out: the held row redrawn by the reply's arrival (its count and marker), with the light not drawn again while held.

# Design

- Reproduce on main's page under a CPU quota, prebuilt, recording load1 per run. Log the lit sentence, the timeline's arrived length and its finished flag through the hold.
- If the hold drifts as audio arrives, it is a page bug. A held read should keep the sentence it was paused on, so fix the page (judge a held read by the position recorded when it was held) and keep the walk's check.
- If instead the walk's wait is at fault, fix the walk. Either way: no wall-clock settle, conditions only (owner rule 346).

# Acceptance Criteria

- The read-pause check passes under the CPU quota that reproduces this today, and on a busy host.
- A held read's lit sentence does not move until Resume.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned).

Related:
- #2526: the read-pause walks' tap measured before a fresh read's start-follow (a different signature in the same check).
