---
title: 'wrkslots-absent-agent-local-source-remote: recover-absent-agent-rows has no route when a checkout''s only remote is a local alias of its own source repository'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- git
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`recover-absent-agent-rows` has no route for an absent agent row whose only checkout remote is a local alias of its own source repository: a remote that points at the source repository's own `.git`. `assert_remote_distinct_from_repositories` refuses before any containment read. That is by design, because a remote inside the source store proves nothing durable.

# Design

- Add a sanctioned preservation for this case: a protected local rescue ref in the source repository (`refs/rescue/wrkslots/<machine>/<slot>/...`) proven to contain the recorded HEAD.
- Also write a verified bundle outside the store, and record both in the journal.
- Never publish to a public remote.

# Acceptance Criteria

- With a test repository whose absent row's remote is the source's own `.git`, recover creates the rescue ref containing the recorded HEAD.
- It also writes a bundle that `git bundle verify` accepts, and journals both.
- Nothing is pushed anywhere, and a ref that does not contain the HEAD refuses.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. From an audit by the other team.
