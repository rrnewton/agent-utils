---
title: 'wrkslots-heartbeat-foreign-row: heartbeat refuses because of another slot half-applied journal'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-29T12:54:00-05:00
updated_at: 2026-11-30T09:28:00-05:00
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

## Resolution

Landed on main as 2916fd02c (three commits: heartbeat judging only its
own row, the active-delete boundary kept, fail-closed journal scope).
All 10 of the change's files at 2916fd02c are identical to the gated
528a211d4 (gate row pass, failed/incomplete/known-red empty; one
untouched vibe-talk browser step passed on its solo rerun).

A heartbeat now validates only the caller's row: it tolerates the
exact overlap of an outstanding recover-absent-validate-rows batch
through the create path's shared beside-batch helper, steps past
journals provably scoped to other slots (finish, absent-agent,
absent-validate) with a stderr note naming the journal and its
'wrkslots recover' finisher, and still refuses by name when its own
slot belongs to the batch. Proven by
py/wrkslots/tests/test_heartbeat_foreign_journal.py (live batch,
dead-unrecoverable batch, own slot, crash window) and the Rust
differential test_heartbeat_beside_absent_batch_matches_python.

No persisted shape changed (same journal, event, and snapshot
shapes). The older pinned reader (the 5dc97ff3 pin) reads every state
the fix writes: a completed recovery (active holds only the caller,
archived holds the recovered row, global validation passes, the full
event log parses) and the crash-window state (journal at cursor 0,
folding to active+archived until recover completes it).

This landing also closes #1799 wrkslots-live-mutation-journal-reads-interrupted
for heartbeat: a foreign finish journal of any liveness can no longer
be reported to a heartbeat as interrupted or busy, proven by
test_heartbeat_records_beside_live_finish_journal.
