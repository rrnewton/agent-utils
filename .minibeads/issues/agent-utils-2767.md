---
title: 'dagrun-unboxed-cpu-count-reaped-escapees: decide whether an unboxed run should count a reaped escapee''s CPU'
status: open
priority: 3
issue_type: task
assignee: unassigned
labels:
- dagrun
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T00:14:00-05:00
---

# Description

With #2759's per-step reaper, an unboxed run could count the CPU of a reaped `setsid` escapee in its procfs floor. That is closer to the accounting a boxed run gets from its cgroup. #2759 kept the old numbers (option A).

# Design

- Decide whether the stricter unboxed count (option B) is worth it.
- Before any change, list which current steps it would newly time out on `cpu_timeout`.

# Acceptance Criteria

- A decision is recorded with the list of steps that would newly time out.
- Any change comes in its own issue or commit.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Low priority. Unstaffed. Related: #2759.
