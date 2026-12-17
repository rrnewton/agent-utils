---
title: 'vibe-talk-discuss-summary-links: summary links jump inside the thread and show read and own targets honestly'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
labels:
- vibe-talk
created_at: 2026-12-16T19:16:00.599542653+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner P0 via au030-coord, twice ASAP. Owner evidence: thread C0CQFP0852S p1797219970318659. Clicking a summary link jumped him to All and took away the summary he was using as an index. It should jump intra-thread and make navigating and marking done easy.

Prompt changes: summaries must only link unread messages, never the owner's own or already-read ones, even when the prose describes cumulative effect. Each subsection's heading can run 1-5 sentences of high-level prose, not a rigid one-sentence-one-link structure.

Deterministic invariants in code, not prompt hope: the "(HH:MM)" hyperlink always shows strikethrough when its target is read. If a summary still links the owner's own message, that link shows crossed out AND red instead of blue, so he can see the error.

Reproduce the navigation bug first, use the real summary shape as a fixture where possible, and cover read/own/unread link rendering with tests.

# Notes

Resolution: landed in 2176b9bc5f (vibe-talk 0.8.0).

A summary link inside a thread stays in the thread. The stay rule had answered correctly and the jump ignored it, so a thread's own message fell through to the root-message branch and opened All, taking away the summary being used as an index; a citation older than the loaded window now walks the thread back in place and lands with Done on the row.

The prompt cites unread messages only, never a read one or the owner's own, even where the prose describes their cumulative effect, and a heading's prose runs one to five sentences with no citation owed a sentence. The page doesn't take that on trust: the server flags an owner citation in its address, and the strike index crosses the (HH:MM) link itself out wherever its target is read, and crossed out in red where it's the owner's. A saved summary without the flag is judged from the store where the page holds the message.

The walk reproduces the owner's shape — a thread read a page at a time, a summary in the real record's shape citing an older unread, a read one and the owner's own — on a phone and a desk in both schemes, and Done on the landed row crosses its link out live. A follow-up may still cite the owner's message, because a question isn't an index.
