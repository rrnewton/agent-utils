---
title: 'start-globally-unique: a resumed session is not refused for the child processes of its own harness'
status: open
priority: 2
issue_type: bug
external_ref: gh-347
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #347 (the owner, open). After retire-dead-native, start --resume reports "started native session is not globally unique, found 2" although exactly one pane and one harness process exist for the session. The record is kept but send and drain refuse ("pins no harness process"), because MCP and plugin children share the harness foreground process group and are counted as a second owner.

Triage 2026-12-08: still open.

# Design

Uniqueness counts panes and processes that own the session, excluding the descendant process group members of the harness itself. The launched record pins the harness process so send and drain accept it.

# Acceptance Criteria

- The six-agent repro starts and accepts sends with no uniqueness refusal.
- A genuine second pane on the session still refuses.
- Tests cover child-process-group membership and the true-duplicate case.

# Notes

GitHub #347 (the owner, 2026-11-20). Related: GitHub #374 (the same "found 2" shape from stale shells) and GitHub #327 session binding.
