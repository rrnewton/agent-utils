---
title: 'self-healing-declarative-plan: make recovery declarative and idempotent, with an external watchdog'
status: open
priority: 2
issue_type: task
external_ref: gh-334
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #334 (a bot account, open). A history of self-healing features and the outages each missed, with a plan to make recovery declarative and idempotent. Comments add: a user-manager crash takes every watcher down with it, so something must sit outside the user manager; and a live-but-deaf coordinator is escalated, not called healthy.

Triage 2026-12-08: open, redacted and rescoped. The team driver parts are owned by #1414 team-restore-driver and the resume-brief and notification-on-revival parts by #1131 restore-resume-brief, so both are removed from this scope. What remains is the external watchdog and the declarative, idempotent desired-state model around it.

# Design

An external watchdog path for user-manager death (lingering plus a system-level or external reviver), and declarative desired-state reconciliation as the single recovery model it invokes, beside #1414 rather than replacing its driver. A live-but-deaf coordinator is escalated, not reported healthy.

# Acceptance Criteria

- Killing the user manager still results in team recovery via the external path.
- Recovery from the same desired state is idempotent across repeated runs.
- A live-but-deaf coordinator is escalated by name.
- Tests or drills cover manager death, deaf coordinator, and repeat recovery.

# Notes

GitHub #334 (a bot account, 2026-11-16) with four comments. Related: #1414 team-restore-driver, #1131 restore-resume-brief, #1559 recovery shepherd (closed), and GitHub #333 reconciler.
