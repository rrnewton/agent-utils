---
title: 'dirsize-tool: newest and oldest modification time and total bytes per subtree'
status: open
priority: 2
issue_type: task
created_at: 2026-12-08T17:25:53+00:00
updated_at: 2026-12-08T17:25:53+00:00
---

# Description

Disk audits need three facts per subtree: how large it is, when anything in it last changed, and how old its oldest entry is. Size alone cannot tell a live cache from an abandoned one, and a directory listing cannot tell whether a subtree was touched yesterday or last year.

A small Rust CLI in agent-utils, with a parallel walker (for example the jwalk or ignore crate). For each requested subtree it reports the newest modification time, the oldest modification time, and total bytes. Existing tools such as dust, dua, diskus and gdu give sizes only, which is why this is a small new tool rather than a wrapper. A RELATED_WORK comparison is required like every top-level tool here.

Define the edges before coding: symlinks (not followed by default), hard links counted once or per name, sparse files, unreadable entries reported by name rather than silently skipped, empty subtrees, and whether directory entries themselves count toward bytes and times. Output must be machine-readable as an option and stable in ordering, with the parallel walk never changing the result.

# Acceptance Criteria

- For a fixture tree, bytes, newest and oldest times match hand-computed values, including a nested subtree.
- Unreadable entries are named and the exit is nonzero or the row is marked incomplete, never a clean total.
- Symlinks are not followed by default and a symlink loop cannot hang the walk.
- Parallel and single-thread runs give identical results on the same fixture.
- CLI help, quickstart and RELATED_WORK comparison ship with the tool.
