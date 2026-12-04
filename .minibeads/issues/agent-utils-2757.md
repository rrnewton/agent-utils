---
title: 'wrkslots-nested-scan-refusal-branch-tests: tests for the nested-scan refusal branches added by #2718A'
status: open
priority: 2
issue_type: task
assignee: cl-nestedscan
labels:
- wrkslots
- tests
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-04T07:50:00-05:00
---

# Description

A follow-up to #2718A, which added new refusal branches to the nested scan. These branches have no tests yet:
- in Python, an undeclared directory failing with ENOTCONN or EIO gives the dead-mount refusal, and a declared checkout failing with EACCES gives `could not be inspected`;
- in Rust, errno 107 or 5 gives the dead-mount refusal, and a declared checkout gets the `could not be inspected` text.

Scope as widened in review: the scan must refuse, in both editions and never by silently skipping, every path it cannot list or inspect: a directory that cannot be listed (the slot root included), an entry whose type cannot be read, a child whose device lstat fails, a `.git` marker that cannot be stated, an entry removed mid-scan (including an untyped entry, for which os.DirEntry answers False from is_dir, is_file and is_symlink instead of raising), and a slot directory already missing when the scan starts. The tests must reach the production seams (the real lister, the real device function) and each new branch must have a mutation red.

# Design

- Add a test for each branch; revert each branch in turn (a mutation) to show its test fails.
- Fix `USER_GUIDE.md` around line 1192: use lstat-only wording, or catch listing errors.
- NITs:
  - the errno in the refusal text;
  - a doc comment on the scan function;
  - reuse `storage_state::is_dead_mount_errno`;
  - the guide's line length.

# Acceptance Criteria

- Each of the four branches has a test that passes now and fails against df1292265's behaviour.
- The guide's wording matches the code.
- The NITs are addressed or answered in Notes.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-edenwalk, right after #2718A lands; taken over by cl-nestedscan on 2026-12-04 (liaison 1738). Related: #2718; follow-up #2785 (a `.git` marker that is a fifo blocks the scan's read, both editions).

Acceptance criterion 1, as evidenced: the new tests take seams that df1292265's code does not have, so they cannot run against it. The evidence is a mutation per branch on the landed change instead: reverting each branch (root-missing arm, vanished-entry arm, listing-error filing, entry-type handling in Rust; child-stat ENOENT skip, untyped-vanished lstat, listing-error filing and the missing-root retry in Python) makes its test fail, and the earlier 0o000 permission test was shown unable to catch a lister that swallows listing errors (hence 0o100).

NIT answers: both editions print errno names in the same "(errno N NAME)" place from their own literal tables (EPERM, ENOENT, EIO, EACCES, ENODEV, ENOTDIR, EROFS, ENAMETOOLONG, ELOOP, ENOTCONN, EHOSTDOWN, ESTALE): identical copies, kept in step by a parity test. The dead-mount refusal reads "dead FUSE entry at X, owning slot S (errno N NAME)" in both. The scan doc comments and the guide name what refuses; a slot directory missing at scan start names the absent-row recovery commands. The Python tests assert the failing path and errno. The permission tests are skipped by pytest (Python) or return early with a skip line (Rust) when the effective uid is 0. Answered rather than fixed: when a directory's own lstat fails ENOENT but its listing succeeds, Python skips the device check on its children (pre-existing); an entry literally named `.git` is never device-checked in either edition (pre-existing); in Rust a symlink whose type read fails but whose lstat succeeds is listed through the link, which can only over-refuse; Python can file the slot root twice when both its lstat and its `.git` marker's lstat fail (harmless). The whole change lands as one commit whose body carries "#2757 wrkslots-nested-scan-refusal-branch-tests".
