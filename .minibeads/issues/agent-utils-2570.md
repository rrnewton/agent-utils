---
title: 'wrkslots-heartbeat-foreign-row: heartbeat refuses because of another slot half-applied journal'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-29T12:54:00-05:00
updated_at: 2026-11-29T12:54:00-05:00
---

# Description

Registry-wide heartbeat outage (2026-11-29): while one actor's journal was
half-applied, `wrkslots heartbeat` for EVERY slot refused with exit code 3:
"REFUSED: slot '<another slot>' is active on <machine> and archived on
<machine>". The heartbeat time-to-live is 1 hour, so heartbeat loops stopped
and leases would have expired even though the callers' own rows were healthy.

A heartbeat must never refuse because of a foreign row's state. It validates
only the caller's row, or it applies / waits on an in-progress journal's
intent; a different slot being both active and archived (the half-applied
state written by a concurrent recovery, see the companion issue) is not the
caller's failure and must not block, refuse, or misreport the caller's
heartbeat. The same failure mode matters on any registry; the report came
from another team's registry with ~100k events, where the half-applied state
stayed visible long enough for every heartbeat loop to hit it.

The recovery that worked: stop the actor, then run recover with a long lock
wait ("archived with validation outcome unknown").

# Design

- A heartbeat validates only the caller's own row. A foreign row that is both
  active and archived is ignored by the heartbeat, or the heartbeat applies /
  waits on that journal's recorded intent and then validates only its own
  row; it never refuses (exit 3) because of the foreign row.
- Where the heartbeat must read registry-wide state, the foreign
  half-applied state is classified by its journal: a live journal owner reads
  as busy (wait / retry), a proven-dead owner reads as recoverable by
  `recover`, and neither classification is reported as the caller's own
  refusal.
- The fix must land in the Python package. Anything persisted stays readable
  by an older pinned reader: no new required field, event, or state shape
  that an older reader would reject or misread.
- If the Rust edition (wrkslotsd) has the same heartbeat path, it must match,
  proven by a cross differential; if it does not, say so with evidence.
- Relation to #1799 wrkslots-live-mutation-journal-reads-interrupted: that
  issue is about a live remove journal reading as "interrupted" to a
  concurrent heartbeat. This fix must state whether it closes #1799 as well
  or only overlaps it, with the proving test named.

# Acceptance Criteria

- A deterministic red-then-green test constructs the half-applied state (a
  journal past its first write with the archived side written and the active
  row still present) in a throwaway project, and shows heartbeat for an
  unrelated slot succeeds today-refused / after-fix-succeeds.
- Heartbeat for the affected slot itself still reports its own row truthfully
  (its own active/archived conflict is a named, recoverable outcome, not a
  silent success).
- No heartbeat path refuses with exit 3 naming a foreign slot; a live foreign
  journal reads as busy and a dead one names recover, neither as the caller's
  refusal.
- The #1799 verdict is stated (closed by this fix, or not, and why), backed
  by a test or a code citation.
- Python and Rust editions agree where both have the path (cross
  differential), and an older pinned reader still reads every state the fix
  writes.
- Focused wrkslots suites pass; a hot-host run under a 25% CPU quota
  confirms heartbeat still answers while a foreign journal is half-applied.

# Notes

Reported 2026-11-29. Companion to the non-atomic absent-validation recovery
filed alongside this issue; the event-replay cost that kept the half-applied
state visible is tracked separately (#2567 wrkslots-event-replay-snapshot).
Reproduction and tests use throwaway projects only.
