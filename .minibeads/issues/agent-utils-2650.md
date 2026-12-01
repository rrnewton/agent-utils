---
title: 'vibe-talk-search-unmatched-interleave: the search-unmatched walk fails "All channels did not interleave the other channel''s hit" on unrelated trees'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T00:20:00-05:00
updated_at: 2026-12-01T00:20:00-05:00
---

# Description

`vibe-talk.check.search-unmatched-browser` was listed known-red under #2175 for waits under load. Its recent reds are an assertion instead: "desk: All channels did not interleave the other channel's hit" (vibe-talk/tests/search_unmatched_browser.py, about line 609). The walk presses All channels and waits, with the hang backstop (`walk.until`, 120 s), for a fourth server hit to appear in the list; the red means it never did.

Kept step logs with this form, all on unrelated trees: the gates on f28d3d49 (2026-11-29 8:58 PM ET), 3f2ad749 (3:36 PM ET) and f869b647 (2026-11-28). The step had 9 reds in the 7 days to 2026-12-01, none on a main-tip gate.

Pre-fix check: every red head has the 120 s backstop (6cd9cf648) and lacks 31437769b (#2569 batch f, 2026-11-30), which changed this walk's setup waits. That change may have fixed the cause (inference, not shown): a setup step that raced the page could leave All channels unpressed.

The #2536 known-red migration drops this step's entry, so these reds are no longer labelled known-red.

# Design

- First, solo runs of the walk on current main at load1 >= 237 (record load1 per run). If it stays green, record that and close as fixed by 31437769b.
- If it reproduces, name the cause from the walk's state at the failure (the scope line, the requests sent, the hits shown) before changing anything; fix the walk if it pressed too early, or the page if All channels did not search every channel.

# Acceptance Criteria

- Either main is shown green under load (runs and load1 in Notes) with the reds placed before 31437769b, or the cause is named and fixed with a red-first test.
- The interleave check stays a wait on the condition under the hang backstop.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Found while drafting #2536's dry-run list. Related: #2175, #2569, #2536.
