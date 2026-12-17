---
title: 'dagrun-journal-memory-design: peaks and caps where receipts can read them'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- dagrun
created_at: 2026-12-17T02:12:43.457362056+00:00
updated_at: 2026-12-17T06:17:56.349133564+00:00
---

# Description

[galaxy mu-shadow] Design only, in ai_docs/plans/2026-12-16-dagrun-journal-memory.md. Dagrun already measures per-step peaks, applied ceilings, and memory.events counters for its profile row. The journal step_end a receipt binds carries none of it, so a reader has to find a profile store that may not exist on the host that ran the step.

# Design

- The fields keep the profile row names, absent stays absent, and cap_is_learned rides beside the ceiling because learned history is what makes two venues OOM at different caps without either being wrong.
- Both editions write the same fields from one reading, the cross differential covers the set, and version bumps ride in the same commit.
- Memory is distributional with hard edges: OOM beside a pass is already the step outcome, reclaim at the cap is a sizing finding, and peaks compare across a cohort rather than pair by pair.

# Acceptance Criteria

- A lane can staff both editions from this document.
- No code while the gate owns the heavy work.

# Notes

[galaxy mu-shadow] Implementation prep stacked: Python fields tested with fixture cgroups, Rust mirrored with its own unit test but cargo has not run, because the gate owns the heavy work. Dagrun 0.17.0 in both editions.
