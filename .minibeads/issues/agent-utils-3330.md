---
title: 'disk-compliance-watcher: scheduled strict disk checks reach the coordinator'
status: open
priority: 1
issue_type: feature
assignee: storage030
created_at: 2026-12-19T02:30:00+00:00
updated_at: 2026-12-19T02:30:00+00:00
---

# Description

[galaxy-preview storage030] The strict-disk-usage skill ships a read-only checker,
but nothing runs it on a schedule or delivers violations to a coordinator. Wire it
into tick-hub or the watcher: background I/O sampling that warns when writes land
directly on home instead of loop images, open-file checks for agents outside
designated areas, and a per-team status a coordinator can act on without reading
raw counters.
