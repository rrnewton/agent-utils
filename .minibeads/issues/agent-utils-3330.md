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

Fleet attribution limit: processes split by team only when their working directory
sits under a named project root. Coordinators, repro lanes in lane folders, and
harness pairs stay unattributed rather than guessed, because no record ties a pid
to a team once its cwd leaves the project tree.

The watcher must handle two I/O costs the one-shot checker can't. Deleted scopes
vanish between samples, so it should sample more often and keep the last-seen
counter per scope. Direct md0 writes include loop writeback, so alerts should
name the top leaves and read as a prompt to look, not proof.
