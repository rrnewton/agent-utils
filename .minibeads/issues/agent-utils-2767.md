---
title: 'dagrun-unboxed-cpu-count-reaped-escapees: decide whether an unboxed run should count a reaped escapee''s CPU'
status: closed
priority: 3
issue_type: task
assignee: unassigned
labels:
- dagrun
created_at: 2026-12-04T05:14:00+00:00
updated_at: 2026-12-18T12:38:11.160161381+00:00
closed_at: 2026-12-18T12:38:11.160160389+00:00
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

Decision (2026-12-18): option A. The issue's premise doesn't hold,
because an unboxed dagrun run doesn't reap escapees at all. Custody
never activates without a step cgroup, since that's the only positive
identification an adoptee has, and `py/dagrun/orphan_custody.py` says
so in its module docstring. The capabilities registry also keeps
uncontained `cpu_timeout` at false.

There's therefore no list of steps that would newly time out. Nothing
records escapee CPU per step in an unboxed run, and collecting it
needs a telemetry mechanism first. The opt-in pid namespaces from
#2922 slice 1 give a step an identity boundary, but they don't record
that CPU today. If option B is wanted later, it starts as a telemetry
issue, not as a change to the procfs floor.
