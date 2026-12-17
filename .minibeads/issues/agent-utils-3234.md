---
title: 'vibe-talk-unread-flip-scroll: a flipped message never takes the reader'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T01:42:33.132430417+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner UI P0 via au030-coord: a previously read message flips unread asynchronously and the screen scrolls back to it, losing his place (Discord thread 1582892127602614275). A thread entered on held rows with nothing unread leaves its landing owed to the read behind them, and that landing never asked whether the first unread was one the read brought or one the page already held read. Remember what stood read when the landing was left owed, and never land on one of those; a genuinely brought unread still lands. #3216 fixed grouping and replacing pages, but it never touched this landing.

# Notes

Resolution: landed in 93010b020c (vibe-talk 0.10.2), with a test-expectation repair in 41e86db87e.

A thread entered on held rows with nothing unread leaves its landing owed to the read behind them, and that landing never asked whether the first unread was one the read brought or one the page already held read. The entry now remembers what stood read when the landing was left owed, and the read's landing skips those messages, while an unread the read genuinely brings still lands. The reproduction asserts the flip really happened before it asserts the reader stayed put, and the scroll-stability walk is green on a phone and a desk.

This doesn't stop flips themselves. Another device, a write that never landed, and a saved copy ahead of the server can still put a message back to unread; it just can't take the reader there any more. #3216 fixed grouping and a replacing page speaking for rows it didn't carry, and it never touched this landing.
