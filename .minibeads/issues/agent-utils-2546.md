---
title: 'mention-jump-paging-wait: the mention-jump walk gives the history-paging step a fixed 20 s to draw, so it goes red under host load'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- test-robustness
- hot-host
created_at: 2026-11-28T23:02:00-05:00
updated_at: 2026-11-28T23:02:00-05:00
---

# Description

`vibe-talk.check.mention-jump-browser` (`vibe-talk/tests/mention_jump_browser.py`) is red in 76 gate-ledger rows on 74 heads (2026-11-12 to 2026-11-29). Recent heads: b7d0237a, 357afed3, 7c346872, 4a0f6bf7, fc9b1570, aba81e83. The kept evidence (gate run 1795923051711476491-1214bb05) fails in the history-paging step:

    File "vibe-talk/tests/mention_jump_browser.py", line 386, in walk
        reader.wait(f"() => document.querySelectorAll('#discord-log > li').length > {rows_now}",
    File "vibe-talk/tests/mention_jump_browser.py", line 437, in wait
        self.page.wait_for_function(condition, timeout=int(seconds * 1000))
    playwright._impl._errors.TimeoutError: Page.wait_for_function: Timeout 20000ms exceeded.

The walk presses the list's own Older messages control and waits for the older page to draw (the row count grows). `Reader.wait` gives every wait a fixed 20 s, and it drops its `why` text, so the failure is a bare Playwright timeout. 65 of the 76 red rows had 10 or more red steps in the same gate (whole-gate browser starvation at load). Only 6 had 3 or fewer. So this is a wall-clock budget running out under load, the owner's rule 346, not a fault in the page.

Row budgets do not explain a count that never grows. The walk's channel holds 121 messages, and the break-off budgets start at 150 newest plus 150 island rows on a phone (`islands.ts`).

The walk's other clocks have the same shape:
- `settle_rows` gives automatic paging above the landing a fixed 20 s.
- The Summaries-on step gives the first summary request a fixed 10 s.

# Design

- The paging step waits on its completion condition: the older page's rows drawn (the row count grows past the count before the press). The page applies a step's rows in the same task that ends the step's read (`loadOlderTimeline`: `inFlight` cleared, `applyTimelinePage`, control redrawn). The only clock is the shared hang backstop, `browser_waits.HANG_BACKSTOP_MS` (120 s). If it is reached, the failure names the step and prints the Older messages control's state (hidden, disabled, label) and the row count, so a wedged page reads as state, not as a timeout.
- `Reader.wait` uses the same backstop for every wait and raises its named `why` message.
- `settle_rows` and the summary-request wait move from their fixed 20 s and 10 s to the same backstop. Their conditions are unchanged.
- Test only: the page is untouched.
- Left as is: the fixed dwells before the summaries-on and summaries-off `still` checks (1.5 s and 1 s). Under load they can only miss a late move (a false pass), not cause a false red. A follow-up can replace them with the page's summary-drawn condition.

# Acceptance Criteria

- No fixed wall budget shorter than the hang backstop decides a verdict in the walk.
- The walk passes 5 runs unloaded and 5 runs under `systemd-run --user --scope -p CPUQuota=25%`, on main's prebuilt page, with each run's exit status (PIPESTATUS) and load1 recorded.
- `vibe-talk.check.mention-jump-browser` passes in a path-selected gate.

# Notes

Filed by `cl-rule346` at the lead coordinator's request (2026-11-28; number pre-assigned). Related: #1224 (mention-jump-in-view, the walk's origin), #2077 (the hot-host waits in `browser_waits.py`), #2264 (the older-load control states).
