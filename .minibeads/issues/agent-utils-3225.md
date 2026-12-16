---
title: 'vibe-talk-discuss-summary-links: summary links jump inside the thread and show read and own targets honestly'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
labels:
- vibe-talk
created_at: 2026-12-16T19:16:00.599542653+00:00
updated_at: 2026-12-16T19:16:03.886521808+00:00
---

# Description

[galaxy vt-snippet030] Owner P0 via au030-coord, twice ASAP. Owner evidence: thread C0CQFP0852S p1797219970318659. Clicking a summary link jumped him to All and took away the summary he was using as an index. It should jump intra-thread and make navigating and marking done easy.

Prompt changes: summaries must only link unread messages, never the owner's own or already-read ones, even when the prose describes cumulative effect. Each subsection's heading can run 1-5 sentences of high-level prose, not a rigid one-sentence-one-link structure.

Deterministic invariants in code, not prompt hope: the "(HH:MM)" hyperlink always shows strikethrough when its target is read. If a summary still links the owner's own message, that link shows crossed out AND red instead of blue, so he can see the error.

Reproduce the navigation bug first, use the real summary shape as a fixture where possible, and cover read/own/unread link rendering with tests.
