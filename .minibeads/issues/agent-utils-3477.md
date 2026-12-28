---
title: 'merge-queue hangs with git older than 2.50: merge-tree --stdin is not flushed'
status: open
priority: 2
issue_type: bug
created_at: 2026-12-28T13:03:06.705154013+00:00
updated_at: 2026-12-28T13:03:06.705154013+00:00
---

# Description

merge-queue keeps git merge-tree --stdin workers open and waits for the answer to each pair. Git before 2.50 writes that answer into a buffer and flushes it only at the end of its input, so both sides wait for ever. Seen December 28, 2026 on Debian with git 2.47: every test that plans a queue hung; with git 2.51 the same commit passes. The tool itself hangs in the same way, not only its tests.

Wanted: at the start, compare git --version with 2.50 and either refuse with one plain sentence or start one merge-tree per pair (slower, correct). A test with a stand-in git that reports 2.47 shows which.
