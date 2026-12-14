---
title: 'agent-teams-accepts-amend: show and amend one sender accepts_from kinds'
status: closed
priority: 2
issue_type: feature
labels:
- agent-teams
created_at: 2026-12-14T21:49:57+00:00
updated_at: 2026-12-14T21:49:57+00:00
closed_at: 2026-12-14T21:49:57+00:00
---

# Description

## Description

`show`/`probe --json` did not expose a local declaration's `accepts_from`, and
`init --accepts-from` replaces the whole list with default kinds, so fixing one
refused kind meant opening `declaration.json` or rewriting policy. Add
visibility in show/probe and `accepts FLEET [add-kind|remove-kind SENDER
KIND...]`, preserving other rules/fields, empty-kinds-means-all and union
semantics, refusing removal of a sender's last kind. Tests, user guide,
version/changelog.
