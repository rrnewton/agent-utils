---
title: 'vibe-talk-code-block-table: a table flattened into a code block draws as a table'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:06:25.550249798+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner UI P0 via au030-coord: a code block holding a small table renders fine in Slack and totally mangled in vibe-talk (message C0CSYEK66SD p1797458171351129).

The exact upstream text settles the mechanism. The bridge flattened a Markdown table into a fenced, space-aligned block, but it kept the first column's width from before it stripped the links out of those cells, so the second column starts at character 540 and every line runs 650-665 characters. Slack scrolls that sideways; vibe-talk folds long messages, and a folded code block wraps, so the padding becomes screens of blank wrapped lines with the cells stranded in it. This isn't the nested-bullet class: no variation selectors, and the fence parses correctly.

Deliver: the renderer recognises an unlabelled fenced block that is plainly an aligned table with a phantom-width column, and draws it as a real table, so it scrolls inside its row and reads aloud by row. Ordinary code stays code, including a normal aligned table, labelled fences, tabs, and blocks whose columns don't line up. Fixtures keep the real shape, with names scrubbed. Stills on a phone and a desk in both schemes.

# Notes

Status, checked at d54e275c88: the owner's message is fixed in f81bb7a349 (vibe-talk 0.9.2), and this stays open on one clause the fix deliberately went past.

An unlabelled fenced block whose lines are plainly aligned columns draws as a real table now, so it scrolls inside its row and reads aloud by row, while Copy text still copies the fence as written. Labelled fences, indented code, two aligned columns, empty cells, blank lines, tabs, unaligned blocks and nested fences all stay code, and the fixture keeps the real phantom-width shape.

Residue: this issue also says a normal aligned table stays code, and asks for a phantom-width column specifically. There's no phantom-width condition in the code, and the test asserts that a normally padded table converts too. Either narrow the detector to the phantom case, or record the decision that a plainly aligned table should draw as one and amend the acceptance here. That's a product call, not something to settle by closing the issue.
