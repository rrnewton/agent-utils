---
title: 'vibe-talk-reader-back-forward: one connected stream, both ways'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T19:54:28.852633903+00:00
updated_at: 2026-12-17T19:54:28.852633903+00:00
---

# Description

[galaxy vt-snippet030] Owner request 123 via au030-coord. Back after the reader advanced should smoothly transfer to the last sentence of the previous post, back and forward consistent across boundaries, remembering what was previously read even when archived posts were skipped. Most of #2623 shipped, but it stayed open and its gaps are the complaint: no forward redo, the last chunk rather than its last sentence, nothing kept with autoplay off, and a row the page no longer draws makes Back restart chunk 1.
