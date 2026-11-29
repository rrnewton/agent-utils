---
title: 'search-server-only-word-judging: only the server judges the words, so a far hit the page own matcher misses can grow into a row the search hides'
status: open
priority: 3
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-29T00:07:00-05:00
---

# Description

`#2507` makes far cards pass the page's own filters beyond the words (Links, the author filter). The words themselves are judged by the server alone. If the server's FTS5 trigram search matches a hit that the page's own matcher (`rowMatches` on `data-search`) does not, the hit stands as a card, and once grown its row is hidden by the words. That is the path `#2507` removed for Links and Mine.

It is the same path with or without Links or the author filter, because `placedCardFilter` returns null when no filter is on. The page's word match is one of "anything else that hides loaded rows". It is pre-existing R4 behaviour, and rare.

# Design

Either accept and record it, or run `rowMatches(card, matchNode, text)` in the card filter all the time. The cost of the second is dropping matches only the server found. The liaison decides.

# Acceptance Criteria

- If fixed: a far hit that the page's matcher misses is not drawn as a card. A walk with a server answer the page's matcher rejects checks it, and it fails on main.
- If accepted: `#2426` records it.

# Notes

Numbered by coordb on 2026-11-28 when it approved the `#2507` review findings (F7 -> `#2521`, F12 -> `#2522`), from the cold review of `#2507`'s 8f1c5544. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is the review's finding 12 (residual risk).

Related: `#2507`, `#2426`.
