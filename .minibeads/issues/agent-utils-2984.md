---
title: 'vt-banner-compact: make the trouble banner one line with a dismiss X'
status: closed
priority: 1
issue_type: feature
assignee: vt-page
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-09T00:00:00-08:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner P0 (au030 package vt-banner-compact, tip 52813b2149): the summaries
trouble banner takes too much screen. The owner's words: much smaller header,
one line when collapsed, an X on the right to dismiss it, no pill, no
whitespace, Details inline.

The collapsed banner becomes one line: the standings inline as plain text
(no pill chips, no reserved slot), Details inline beside them opening the
full reasons as the same overlay below, and a dismiss X at the right edge
(aria-label "Dismiss this notice"). One height (2.75rem) for every visible
standing keeps R12: live standing changes move nothing below.

Dismissal rides #2720's landed synced per-failure identity with its marker
restyled to the same compact line; the original package's per-tab session
dismissal is superseded by the synced one.

Phone: the short text ellipsizes on one line; Details and X stay at the
right. Touch targets stay 2.75rem.

# Notes

## Resolution (2026-12-17 reconciliation)

Shipped in `279616f848` and still current: the trouble banner is one
2.75rem line with plain-text standings, Details inline, and a dismiss X at
the right, ellipsizing on a phone while the controls stay put. Dismissal
rides #2720's synced per-failure identity. The browser scene measured
140px before and green after.
