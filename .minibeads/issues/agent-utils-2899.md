---
title: 'non-systemd-team-recovery: a first-class recovery path where no user manager runs'
status: open
priority: 2
issue_type: feature
external_ref: gh-355
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #355 (the owner, open). In a dev container without a systemd user manager, install-units writes units that never run, watch only reports restore-report existence, and nothing invokes team kick or verify. Every agent died one night and nobody noticed for twelve hours.

Triage 2026-12-08: still open. The foreground team driver already exists (#1414); what is missing is the periodic installer for a non-systemd host and health evidence from that periodic path.

# Design

A non-systemd installation path writing the same boot-restore and periodic team-kick entries as crontab lines (or a watch duty that invokes the team driver where cron is also absent), with the same health evidence as the unit path. No second driver: the installer only schedules the existing foreground driver.

# Acceptance Criteria

- In a container without a user manager, dead agents are detected and kicked on the periodic cadence.
- Installation is idempotent and removable.
- Health output matches the systemd path evidence shape.
- Tests cover install, kick-on-dead, and no-op-on-healthy.

# Notes

GitHub #355 (the owner, 2026-11-22). Related: #1414 team-restore-driver already runs the driver in the foreground; this is its non-systemd periodic invocation and health path.
