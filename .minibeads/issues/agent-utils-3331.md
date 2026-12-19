---
title: 'vibe-refresh-one-cause: one dated notice per provider rate limit'
status: open
priority: 1
issue_type: bug
assignee: storage030
created_at: 2026-12-19T02:45:00+00:00
updated_at: 2026-12-19T02:45:00+00:00
---

# Description

[galaxy-preview storage030] Six rate-limited timeline reads painted refresh
failures across views because each column carried its own stale reason and the
thread list carried none. The page should show one dated provider cause and let
columns reference it.
