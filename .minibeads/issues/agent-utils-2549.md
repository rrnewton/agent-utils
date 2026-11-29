---
title: 'older-step-discarded-by-read: a timeline read that starts while an Older messages step is loading discards that step, so the press draws nothing'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- page
- hot-host
created_at: 2026-11-28T23:21:00-05:00
updated_at: 2026-11-29T10:56:00-05:00
closed_at: 2026-11-29T10:56:00-05:00
---

# Description

**Owner-visible symptom.** On a slow phone, a reader presses "Older messages". If any live update lands while the step is loading, the press does nothing: no older rows are drawn, the control comes back idle as "Older messages", and nothing retries. The reader has to press again, with no sign that the first press was lost.

**How it was found.** #2546 mention-jump-paging-wait. The `vibe-talk.check.mention-jump-browser` walk presses the list's own Older messages control after a live reaction has arrived on a row above the landing. Under `systemd-run --user --scope -p CPUQuota=25%`, on main's prebuilt page, the walk got stuck in 2 of 5 runs, and in 1 of 6 runs of an instrumented copy (load1 148-171). Every unloaded run drew the older page.

**Probe evidence** (instrumented copy, stuck run, phone 393x852):
- **The control before and after the press** (both read in the same evaluate as the click): before `{disabled: false, label: "Older messages"}`, after `{disabled: true, label: "Loading older messages…"}`. The press landed on an enabled control and started the step.
- **Requests after the press, stuck run:**
  - 0.00 s `timeline?view=flat&limit=50&before=260&reason=older`
  - 0.08 s `timeline?view=flat&limit=50&after=flat@5&reason=mutation`
  - 4.38 s `freeze-report`
  - 40.39 s `timeline?view=flat&limit=50&after=flat@6&reason=poll`

  45 s after the press: 61 rows (unchanged), control `{hidden: false, disabled: false, label: "Older messages"}`.
- **Requests after the press, good runs:** the same older read at 0.00 s. The rows grew 61 to 91 at 0.41-0.71 s, and the mutation read went out only after that (0.41 s in one run). The mutation read is the delta read the earlier live reaction asked for. On the starved host it was delayed into the older step's flight.

**The path** (`vibe-talk/web/src/view/channel/readcore.ts`):
- `loadTimeline()` begins with `const generation = ++loadState().generation;` for every timeline read: newest, delta, mutation, poll.
- `loadOlderTimeline()` captures `loadState().generation` before its read. When the read lands, `if (context !== channelContextKey() || generation !== loadState().generation) return;` returns without drawing.
- Its `finally` clears `inFlight` and redraws the control idle. `olderPages().cursor` is unchanged, and no retry is scheduled.

So any timeline read that starts during an older step's flight silently discards that step. The global generation is meant to drop stale newest-page answers, but it also invalidates a step back whose cursor and channel are still valid.

# Design

Direction only, not implemented here:
- The older step re-validates what its answer depends on: the same channel and context, and `olderPages().cursor` still equal to the cursor it sent. It stops checking the global read generation, which every unrelated read moves.
- Or: a per-kind generation (newest/full reads vs. older steps), so a delta or mutation read does not invalidate a step back.
- Or, at least: when an older step is discarded while its cursor is still current, it is retried once (or the control says the step was lost and offers it again), so a press is never silently dropped.
- Any of these keeps the existing protection: an older page from a previous channel or context, or from a cursor that a full reload reset, is still never drawn.

# Acceptance Criteria

- A live update (a mutation or delta read) that starts while an Older messages step is in flight no longer discards the step: the older page is drawn, and the control ends idle with the rows grown.
- A page test reproduces the overlap deterministically (the older read held open until a mutation read has started). It fails on main before the fix (a negative on main) and passes after it.
- The change that fixes this also lifts the #2546 quarantine of the history-paging stage in `vibe-talk/tests/mention_jump_browser.py`, in the same commit (remove `PAGING_QUARANTINE`, `--include-quarantined` and the skip). The walk then passes 5 runs at `CPUQuota=25%` with the stage running.

# Notes

Filed by `cl-rule346` at the lead coordinator's request (2026-11-28; number allocated by the coordinator), from the #2546 probe. Related: #2546 mention-jump-paging-wait (the walk whose paging stage is quarantined as a stopgap; this issue's fix is its lift condition), #2264 (the older-load control states), #1224 (mention-jump-in-view).

## Resolution

Landed on `main` as 8845cf941 + b616f5bed (tip b616f5be), live in the release bundle 2026-11-29 (deploy-history 10:34:45 AM ET, 15-minute watch clean). Owner fast track; gated in owner gate ticket 1795957174702470061 on c5b6c91a7 (its one red step, `vibe-talk.check.keyboard-browser`, passed its exclusive rerun; that walk defect is filed separately as #2562).

- 8845cf941: `loadOlderTimeline` and `loadOlderPage` (and the timeline catch path) re-validate by channel/context and the cursor (or around seed) the step was sent from, instead of the global read generation that every mutation/delta/poll read moves. A mutation read starting mid-flight no longer discards the step. A genuinely stale answer (the cursor moved meanwhile) is never drawn; the step is retaken once from the cursor now held, and a second stale answer sets `failedAt`, so the control shows the existing #2264 "Couldn't fetch older messages … Tap to try again" state instead of a silent idle button. The same commit removes `PAGING_QUARANTINE`, `--include-quarantined` and the skip from `vibe-talk/tests/mention_jump_browser.py`, lifting the #2546 stopgap.
- b616f5be (liaison F1): the four stale-retry returns are awaited, so the enclosing `finally` no longer clears `inFlight` and redraws the control idle while the retry is on the wire (a press then sent a second read from the same cursor).
- Deterministic evidence: held-read tests at module level (`vibe-talk/tests/js/view/readcore.test.mjs`) and page level (`vibe-talk/tests/js/page/scrolling.mjs`, both routes, exact row ids, no duplicates, reader's row within 0.5 px) fail on main before the fix and pass after it. Full JS glob 3535/3535, typecheck and strict mypy green. Browser: the de-quarantined mention-jump walk passes 5/5 unloaded and 5/5 at `CPUQuota=25%` (phone and desk); on main under the same quota it fails with the probe's signature (rows stuck at 61, control idle).
