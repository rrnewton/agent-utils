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
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

A follow-up to #2718A, which added new refusal branches to the nested scan. These branches have no tests yet:
- in Python, an undeclared directory failing with ENOTCONN or EIO gives the dead-mount refusal, and a declared checkout failing with EACCES gives `could not be inspected`;
- in Rust, errno 107 or 5 gives the dead-mount refusal, and a declared checkout gets the `could not be inspected` text.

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
