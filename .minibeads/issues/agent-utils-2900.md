---
title: 'lane-task-cap: per-agent task cap and pid-pressure watch duty'
status: open
priority: 2
issue_type: feature
external_ref: gh-356
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #356 (the owner, open). One agent's recursive fork bomb filled the container cgroup pid limit and every harness on the host failed to fork. Inside the container the cgroup filesystem is read-only, so per-agent pids.max is unavailable from there.

Triage 2026-12-08: still open, related to #1829 wrkslots-cgroup-liveness-design; reuse its cgroup hierarchy and bounded command paths rather than designing a separate hierarchy for task counts.

# Design

Where the host allows, start runs an agent under a task cap (scope TasksMax or a writable delegated cgroup), recorded in the profile. A watch duty detects pid pressure, names the registered agent whose descendant tree holds the most tasks, reports it, and optionally stops that tree so other agents survive. At minimum team verify reports pid headroom.

# Acceptance Criteria

- A fork-bomb agent is capped or stopped while sibling agents keep running.
- Team verify reports pid headroom.
- Tests cover pressure detection, largest-tree attribution, and the no-cap-available host.

# Notes

GitHub #356 (the owner, 2026-11-22). Related: #1829 (open), and cgroup memory limits exist per slot; this is the task-count axis.
