---
title: 'wrkslots-other-1mib-journal-readers: the remaining 1 MiB finish-journal readers read at the journal bound, so an oversized journal neither stalls recovery nor blocks create'
status: open
priority: 2
issue_type: bug
assignee: cl-census
labels:
- wrkslots
created_at: 2026-12-01T11:28:00-05:00
updated_at: 2026-12-01T11:28:00-05:00
---

# Description

#2676 (wrkslots-finish-journal-size-bound-reads-as-helper) moved the helper barrier's finish-journal reads from a 1 MiB bound to the general journal bound (16 MiB). Other finish-journal readers still use 1 MiB. On an oversized journal they are not unsafe (they refuse or skip), but they stall or jam:

- `recover`'s scoped-journal roll-forward (Python `cli.py`, about lines 17107-17112) skips a larger journal silently, so it is never rolled forward;
- create-journal classification through `_read_stable_physical_journal` (about line 17256, called near 17974) refuses host-wide for a dead-owner finish journal. That blocks `create` (about 51704 and 51994) and batch-seal recovery (about 71677);
- the Rust edition has the same bound in `recover_main_write.rs` (about line 188) and `classify_journals.rs` (about line 184).

The #2676 end-to-end test met the second one: a completed finish journal over 1 MiB made `create` refuse through the classification, naming the journal.

# Design

- Every finish-journal reader reads at `_JOURNAL_BYTES_LIMIT` (16 MiB), as `_load_journal` and the helper barrier do. Over that bound, the reader refuses or skips by NAME (file, size, bound, remedy), never silently.
- The Python and Rust editions change together, with the same words.

# Acceptance Criteria

- A finish journal between 1 MiB and 16 MiB is rolled forward by `recover`, classified by create-journal classification, and read by the Rust `recover` and classify paths, in both editions.
- A journal over 16 MiB is refused or skipped by name in each reader, never silently.
- Tests cover each reader with a journal between the two bounds and one over the larger bound.

# Notes

[opus 5] Filed 2026-12-01 by cl-census at coordb's request: a follow-up from the #2676 review. Line numbers are as of main 1a95c78e5.
