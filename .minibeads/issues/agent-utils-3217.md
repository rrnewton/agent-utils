---
title: 'vibe-talk-search-typing-again: activating search and typing never run the full search in the keystroke'
status: in_progress
priority: 1
issue_type: bug
created_at: 2026-12-15T18:00:00.000000000+00:00
updated_at: 2026-12-15T18:00:00.000000000+00:00
---

# Description

[pluto vt-rel030] Owner, 2026-12-14 17:27 and 17:30 ET: "Activating search takes forever and typing lags." and "If we don't have messages don't show results yet. Don't lag my typing."

The fast/deferred split from #1913 only fired over 200 DOM rows, while residency (#2427, #2862) keeps 150 rows on a phone and 200 on a desk, so an ordinary channel ran the full pass — seams, reply arrows, tallies, the server ask — inside every keystroke again. Typing now always defers the settled pass, opening the bar focuses the field first and defers its drawing into the same pending pass, later keys replace that pass and don't re-measure the screen, Enter flushes it, and closing cancels it. A long list keeps its proven fast visibility pass; an ordinary list keeps its rows until the settled pass, so no result shows before the page has it.

The regression test counts the work, not a clock: 150 rows, an input event, no count written and exactly one settled pass pending, then the pause lands it. Related: #1976 vibe-talk-client-perf.
