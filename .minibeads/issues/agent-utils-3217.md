---
title: 'vibe-talk-search-typing-again: activating search and typing never run the full search in the keystroke'
status: closed
priority: 1
issue_type: bug
created_at: 2026-12-15T18:00:00.000000000+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[pluto vt-rel030] Owner, 2026-12-14 17:27 and 17:30 ET: "Activating search takes forever and typing lags." and "If we don't have messages don't show results yet. Don't lag my typing."

The fast/deferred split from #1913 only fired over 200 DOM rows, while residency (#2427, #2862) keeps 150 rows on a phone and 200 on a desk, so an ordinary channel ran the full pass — seams, reply arrows, tallies, the server ask — inside every keystroke again. Typing now always defers the settled pass, opening the bar focuses the field first and defers its drawing into the same pending pass, later keys replace that pass and don't re-measure the screen, Enter flushes it, and closing cancels it. A long list keeps its proven fast visibility pass; an ordinary list keeps its rows until the settled pass, so no result shows before the page has it.

The regression test counts the work, not a clock: 150 rows, an input event, no count written and exactly one settled pass pending, then the pause lands it. Related: #1976 vibe-talk-client-perf.

# Notes

Resolution: landed in 5e231333f0 (vibe-talk 0.5.10), with the browser walks taught to wait for the deferred pass in 9ad7dcd8c1 and 00bdbdd823.

Typing always defers the settled search pass now, because the old over-200-rows split never fired on a resident list of 150 to 200 and the full pass ran inside every keystroke again. Opening the bar focuses the field first and defers its drawing into the same pending pass, later keys replace that pass instead of adding work, Enter flushes it, and closing cancels it. A long list keeps its fast visibility pass, while an ordinary list keeps its rows until the settled pass, so no result shows before the page has it.

The regression test counts the work rather than a clock: 150 rows, an input event, no count written and exactly one settled pass pending, then the pause lands it. Clearing the field still runs at once, which is #2423's deliberate rule.
