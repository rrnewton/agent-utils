---
title: 'server-hits-pill-pane-flake: the server_hits walk is flaky under load (fetching pill or Discuss pane not drawn, light-phone-nokeyboard)'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-29T23:58:00-05:00
updated_at: 2026-11-29T23:58:00-05:00
---

# Description

`vibe-talk/tests/server_hits_browser.py` fails about 1 run in 3 at CPUQuota 25%, in its first context (light-phone-nokeyboard) and after its setup has passed, with:

"light-phone-nokeyboard: fetching pill or Discuss pane not drawn: None"

The step:
- writes "fetching the channel…" into the status pill;
- waits until the pill shows those words, then waits for the page to settle;
- reads `TOAST_CLEAR_JS`, which answers null when the status line or the Discuss panel is not drawn or is hidden.
One of the two was not drawn at that moment.

Evidence, 2026-11-29 (found during `#2569`'s batch (g) table; the walk's own code is not part of `#2569`'s change), every run at CPUQuota 25%:
- main's version of the walk, three runs alternating with the batch's version: red once (12 s), green twice;
- the batch's version, three runs: red once (13 s), green twice;
- the batch (g) table's "after" run at q25: red once (21 s).
Same message and same context every time. Pre-existing, at the same rate on both sides.

# Design

Find which of the two was not drawn: the status line (the pill hidden again by the page) or the Discuss panel (not open yet, or closed). Then wait on that element's real state before reading the geometry, under the hang backstop (rule 346: a condition, never a race against the page's own timers). Unloaded, the walk passes.

# Acceptance Criteria

- The missing element and why it is missing at that step are named.
- The walk passes N of N at CPUQuota 25% (load1 recorded) with no change to what it asserts about the pill and the pane.

# Notes

Filed by cl-flaketriage for coordb, 2026-11-29. Not a `#2569` change. In `#2569`'s gate 4 it counts as an untouched-step red only if it recurs there, and then a solo rerun decides.
