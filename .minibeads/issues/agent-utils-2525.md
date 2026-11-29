---
title: 'shots-scene-43-landing-light-timer: screenshot scene 43 checks data-landed, which the page clears 2 s after the landing, so a slow act-to-check path fails it for good'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-28T18:37:00-05:00
updated_at: 2026-11-28T21:41:00-05:00
closed_at: 2026-11-28T21:41:00-05:00
---

# Description

Screenshot scene `43-reply-marker-jumped` (`vibe-talk/scripts/screenshots.py`, act `_act_reply_marker_jump`) taps the reply circle and expects "the earliest reply is lit, at the head of the list". The expectation requires the row's `data-landed="true"` and its top in the top third of the list.

The page clears `data-landed` on a timer, `REPLY_LANDED_MS` = 2000 after the landing (`vibe-talk/web/src/view/channel/replyarrows.ts`); by design the light lasts 2 s. After the landing, the act:
- pauses the light's animation;
- moves the pointer;
- settles 300 ms.
`capture()` then checks page errors and the Discuss panel before it evaluates the expectations. They are retried for `EXPECT_WAIT_S` (5 s), but a cleared attribute never returns. When landing-to-first-check takes longer than 2 s, the scene fails for good, although the page did exactly what it should. The photograph has the same race: a check that passes at 1.9 s can still photograph an unlit row.

Seen in gate 1795897777796128193-e95d19c0 (`vibe-talk.shots.screenshots-phones`, android-412; head f3057e0e, whose page is main as of 2026-11-25). Reproduced on main 981f2ec9's page:
- Unpatched, the scene alone on android-412, 32 runs in batches of 4: 4 failed with the gate's text, all in the first batch (four concurrent cold starts just after the build). The other 28 passed.
- Instrumented, 34 runs at load1 272-280, all passed. The instrumentation was an observer on the row from before the tap, with the first check time recorded on the page clock. The row lights 70-150 ms after the tap, and the first check runs 340-500 ms after the light.
- Under a CPU quota, the run passes at 200, 100, 50, 30 and 10 per cent of a CPU. At 5 per cent it failed with the gate's text: lit at 52,601 ms, cleared at 54,401 ms, first check at 54,999 ms. The position held (row top 52 px in a 766 px list); only the light had gone.

# Design

- Test-only. The harness, not the host's speed, holds the lit state from the landing through the checks and the photograph. For example: Playwright's page clock, paused across that window. Or: judge "lit on landing" from an observer installed before the tap, and photograph a state the harness holds.
- The page keeps its 2 s light; no product change. No wall-clock budget in the check (owner rule 346).

# Acceptance Criteria

- Scene 43 passes under a CPU quota of 5 per cent of a CPU, where it fails today, and on a busy host.
- Its photograph shows the landed row lit.
- The other reply-marker scenes (42, 44) are unchanged.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), from the classification of the new page reds that the liaison asked for (1212). The fix follows #2494.

Related:
- #2526: the read-pause walk's tap measured before a fresh read's start-follow; the same gate run.

## Resolution

Fixed in 135eca57 (`vibe-talk/scripts/screenshots.py`, test-only), gated as 7500f47c: gate 1795917289002750373-b71ef3b4 (full selection), where `vibe-talk.shots.screenshots-phones` and `vibe-talk.shots.screenshots-desks` (which run scene 43 at android-412 and laptop-1280) passed.
- What changed: from just before the tap until the scene is captured, the act holds the page's one timer of exactly `REPLY_LANDED_MS` (read from `replyarrows.ts`). `setTimeout` is put back at once; the scene's after-hook runs the held timer. The act fails loudly if that timer is never asked for.
- Evidence on main 86b0ebb5's page:
  - Under a CPU quota of 5 per cent of a CPU: fixed 4/4 passed; main's harness failed 3/3 (two with the gate's text, one at the act's own landing wait).
  - Unstarved: 12/12; the full phones and desks shards passed; the harness self-test passed (64 controls).
