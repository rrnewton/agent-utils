---
title: 'agentctl-idle-warnings: escalating watcher idle warnings and over-24-hour red alert'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T23:30:00+00:00
updated_at: 2026-12-11T23:30:00+00:00
---

# Description

Time watcher idle and child-done episodes from the #2990 turn end when present, falling back to first-seen only where unknown. Warn the nearest reachable manager at the configured threshold, 4 hours, and 12 hours; over 24 hours is a red alert. Standing is the explicit idle exception; pinned alone is not. Optional defaulted episode fields only, no new episode kind.

# Acceptance Criteria

- Fake-clock or synthetic tests prove the behavior and exceptions.
- Help, user guide, and harness matrix update in the same commit.

Persisted format: optional defaulted fields only, no new episode kind.
Older readers ignore unknown fields. A legacy notified episode is credited
at threshold level only. Standing drops idle-no-verdict; child-done and
API-error episodes still escalate. Pinned is reported, never an exception.
