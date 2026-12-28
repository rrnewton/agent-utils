---
title: 'orphan-restart-journal: doctor retires an exited journal no live lane can rerun'
status: in_progress
priority: 0
issue_type: bug
assignee: mu-provider
labels:
- agentctl
created_at: 2026-12-28T00:00:00+00:00
updated_at: 2026-12-28T00:00:00+00:00
---

# Description

[galaxy-preview mu-provider] An exited restart journal whose exact generation is archived and whose lane no longer exists loops between routes: restart needs a live record, revive --archived restores the newest archive, and grants refuse while the journal pins the name. Doctor now retires only that proved shape into custody, whole and named, while a journal with no exact archive stays standing.
