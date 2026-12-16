---
title: 'vibe-talk-code-block-table: a table flattened into a code block draws as a table'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:06:25.550249798+00:00
updated_at: 2026-12-16T22:06:25.550249798+00:00
---

# Description

[galaxy vt-snippet030] Owner UI P0 via au030-coord: a code block holding a small table renders fine in Slack and totally mangled in vibe-talk (message C0CSYEK66SD p1797458171351129).

The exact upstream text settles the mechanism. The bridge flattened a Markdown table into a fenced, space-aligned block, but it kept the first column's width from before it stripped the links out of those cells, so the second column starts at character 540 and every line runs 650-665 characters. Slack scrolls that sideways; vibe-talk folds long messages, and a folded code block wraps, so the padding becomes screens of blank wrapped lines with the cells stranded in it. This isn't the nested-bullet class: no variation selectors, and the fence parses correctly.

Deliver: the renderer recognises an unlabelled fenced block that is plainly an aligned table with a phantom-width column, and draws it as a real table, so it scrolls inside its row and reads aloud by row. Ordinary code stays code, including a normal aligned table, labelled fences, tabs, and blocks whose columns don't line up. Fixtures keep the real shape, with names scrubbed. Stills on a phone and a desk in both schemes.
