---
title: 'wrkslots-nested-scan-refusal-branch-tests: tests for the nested-scan refusal branches added by #2718A'
status: open
priority: 2
issue_type: task
assignee: mu-edenwalk
labels:
- wrkslots
- tests
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-04T04:30:00-05:00
---

# Description

A follow-up to #2718A, which added new refusal branches to the nested scan. These branches have no tests yet:
- in Python, an undeclared directory failing with ENOTCONN or EIO gives the dead-mount refusal, and a declared checkout failing with EACCES gives `could not be inspected`;
- in Rust, errno 107 or 5 gives the dead-mount refusal, and a declared checkout gets the `could not be inspected` text.

Scope as landed in review: the scan must also refuse on ANY listing failure (a directory that cannot be listed, an entry whose type cannot be read, a `.git` marker that cannot be stated, an entry or the slot root vanishing mid-scan), in both editions, never silently skipping; the tests must reach the production seams (real lister, real device function) and show mutation reds for each new branch.

# Design

- Add a test for each branch, each red on the behaviour before #2718A (df1292265).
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

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-edenwalk, right after #2718A lands. Related: #2718.

NIT answers (round-4 review): both editions print errno names from one shared explicit table (EPERM, ENOENT, EIO, EACCES, ENODEV, ENOTDIR, EROFS, ENAMETOOLONG, ELOOP, ENOTCONN, EHOSTDOWN, ESTALE) in the same "(errno N NAME)" place; the guide names the vanished-entry and unstatable-marker refusals; the Python branch tests assert the refusal names the failing path. Two items are answered rather than fixed: when a directory's re-lstat fails ENOENT but its listing succeeds, both editions consistently skip the device check on its children (pre-existing, identical in both); and an entry literally named `.git` is never device-checked in either edition (pre-existing) — a follow-up candidate if it should ever be filed like other unstatable entries. Every code commit for this issue from the listing-failure round on carries "#2757 wrkslots-nested-scan-refusal-branch-tests" in its body; the first commit predates that convention.
