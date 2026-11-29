---
title: 'older-step-discarded-by-read: a timeline read that starts while an Older messages step is loading discards that step, so the press draws nothing'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- page
- hot-host
created_at: 2026-11-28T23:21:00-05:00
updated_at: 2026-11-28T23:21:00-05:00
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
