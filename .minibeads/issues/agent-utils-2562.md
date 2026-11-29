---
title: 'keyboard-settled-scroll-start: keyboard_browser.py settled() counts a scroll that has not started moving as at rest, so a key scroll still on its way reads as the reader place'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-29T09:35:00-05:00
updated_at: 2026-11-29T09:35:00-05:00
---

# Description

**Symptom.** `vibe-talk.check.keyboard-browser` fails intermittently under parallel gate load in `settings_keys` (`vibe-talk/tests/keyboard_browser.py`): "back from Settings the list was at 3918, not where the reader left it (3945)" — a 27 px difference against a 2 px tolerance. Focused runs do not reproduce it (see Notes).

**Cause.** `Walk.settled()` waits for scroll stillness (four unchanged readings 40 ms apart) and reads that as at rest. Its own docstring names the hole: a scroller that has not started moving yet also reads as at rest. `settings_keys` presses PageUp on the list, then captures `before` through `settled()`; under load the key's animated scroll may not have begun when the stillness window passes, so `before["top"]` is taken before the animation runs. The remaining travel (27 px in the gate instance) lands while Settings is open, and the return check compares against the pre-animation position.

The page is not implicated: the walk's channel is one 100-message read with `has_more: false`, so no older step or paging read can move the list there, and the changed code in the gate that surfaced this is unreachable in the walk.

# Design

`settled()` (or the key-scroll waits built on it) must observe the scroll both starting and stopping: after a key press, wait until the scroller's position first differs from the pre-key position (or the key's target `scrollTop` is reached), and only then wait for stillness. A bounded start window keeps a key that legitimately does not scroll (already at the end it pages toward) from hanging the walk; that case should be distinguishable, not silently at rest. Rule 346 applies: waits are on conditions, the hang backstop is the only clock.

# Acceptance Criteria

- A keyboard walk whose key scroll starts late (under CPUQuota or parallel browser load) no longer captures a pre-animation position as the reader's place: `settings_keys` passes with the scroll animation artificially delayed, and fails on the walk before the fix.
- `vibe-talk.check.keyboard-browser` passes repeatedly under parallel load (the gate shape that produced the failure), with no tolerance widened: the 2 px return tolerance stands.
- Other `settled()` callers keep working: a key that cannot scroll its box still settles promptly rather than waiting out a start window.

# Notes

Found on the #2549 older-step-discarded-by-read owner gate (ticket 1795957174702470061, head c5b6c91a7), where this step was the only red. Focused A/B by mu-olderdrop (cwd = matching worktree, load1 recorded per run): head c5b6c91a7 5/5 unloaded + 2/2 at CPUQuota=25%; main page 26eb1b25 5/5 unloaded + 2/2 at CPUQuota=25% — 14/14 pass at load1 190–275, 0 reproductions on either head. Unassigned: the fix belongs to the keyboard walk's owner, not to #2549.
