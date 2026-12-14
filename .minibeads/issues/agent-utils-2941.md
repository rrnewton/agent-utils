---
title: 'dirsize-tool: newest and oldest modification time and total bytes per subtree'
status: closed
priority: 2
issue_type: task
created_at: 2026-12-08T17:25:53+00:00
updated_at: 2026-12-14T22:00:00+00:00
closed_at: 2026-12-14T22:00:00+00:00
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

## Slice 2 note (2026-12-09)

`--children DEPTH` per-child rows, plus scratch/audit JSON integration.
Slice 1 reports one row per requested subtree, so auditing a scratch root
means enumerating its entries in the caller and invoking (or requesting)
one subtree per entry. Slice 2 adds `--children DEPTH` (0 by default, the
Slice 1 behaviour and JSON exactly): a requested directory also reports
each immediate child -- directory, file, symlink or other -- as a full row
of the same shape (bytes, newest/oldest, counts, incomplete, named errors),
recursing DEPTH levels, so `--children 1` is the per-entry scratch audit
and `--children 2` shows what is inside each entry. The parent row stays
authoritative: hard links are deduplicated within each child row and again
over the whole requested subtree for the parent, so child rows can sum to
more than the parent when one file has names under two children. No scratch
command and no TTL or deletion policy in dirsize: the guides document the
`--children 1 --json` shape a report-only scratch/audit consumer reads,
applying its own age cutoff and never treating an incomplete row as clean.

## Close note

Implemented incl slice2 --children: rs/dirsize tests nested hand-computed, unreadable incomplete, symlink loop, thread-identical, hardlink/sparse/empty, children depth/hardlink/unreadable, help/guides; RELATED_WORK/QUICKSTART/USER_GUIDE. cargo test -p dirsize 11 passed 2026-12-14.
