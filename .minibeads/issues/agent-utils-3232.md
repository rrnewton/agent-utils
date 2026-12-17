---
title: 'vibe-talk-discuss-counts: one labelled counts line'
status: closed
priority: 1
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T23:12:44.013852358+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 082 via au030-coord: Discuss shows two message counts and labels neither. The page printed the unread count as 'Covers N messages', a chunked thread summary carried a server-written 'Covers all M messages' that even included noise, and the merge prompt told the model to repeat it. Print one line from the window the server already sends, naming unread messages summarised, read context and noise hidden, and stop the briefing stating counts at all.

# Notes

Resolution: landed in 5b3c81145b (vibe-talk 0.9.8) and 467a47cc48 (0.10.1).

Discuss prints one line for what a summary is about, from the window the server already sends: the unread messages summarised, the read ones that were context, and any noise hidden. Both numbers were real before and neither was labelled, and the chunked summary's server-written total even included noise the context had dropped.

The server writes no coverage sentence now, the merge prompt forbids counts in the briefing, and a saved summary loses its old sentence when it draws, taken off the drawn tree rather than the server's render. The follow-up also shortened the line and grew the summary pane's floor, because the wrapped line had pushed a citation behind the sticky header on a desk.
