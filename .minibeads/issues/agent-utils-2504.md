---
title: 'search-ask-floor-counts-cards: with no view gaps, the server ask floor, olderOutsideDates and the Searched back-to sentence read the oldest placed far card as loaded'
status: open
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

`olderwalks.ts` `oldestLoadedMs` returns the first `isMessageRow` row of `#discord-log`. Placed far cards are drawn by `discordNode`, which marks them searchable (channelrows.ts), so they count as "loaded". When the view has no gaps, `serverAskBelowMs` falls back to that value.

A refined query:
- The reader types "kes", the server answers, and far cards stand.
- They then type "kestrel". `schedule()` does not render for a non-empty key, and `run()` calls `pathFor` before it renders (core/search/server.ts). So the old cards still stand, and `below` is the oldest old card.
- The server is never asked for "kestrel" hits between that card and the window.

Same root:
- `olderOutsideDates` (`#2425`) compares the date window with a card's time.
- The "Searched the N loaded … back to …" sentence (searchrows.ts) names a card's date.

This existed before R4. R4's code avoids it only when gaps exist.

# Design

For the no-gap fallback in `serverAskBelowMs` and in `olderOutsideDates`, use the oldest HELD row: `viewOldestMs()`, or skip `data-server-hit` rows. Do the same for the "Searched … back to" sentence.

# Acceptance Criteria

- A refined query with far cards standing asks the server below the oldest held row, not below the oldest card. A walk or unit test checks it, and it fails on main.
- `olderOutsideDates` and the sentence read held rows only.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review f1ec, N4 (LOW-MEDIUM; plausible, the path read but not run).

Related: `#2426`, `#2425`.
