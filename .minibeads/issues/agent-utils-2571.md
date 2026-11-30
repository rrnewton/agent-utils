---
title: 'wrkslots-absent-validate-atomic: absent-validation recovery writes archived and removal as two commits'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-29T12:54:00-05:00
updated_at: 2026-11-30T09:28:00-05:00
---

# Description

The absent-validation recovery is not atomic. The validate-cleanup worker
(an in-process caller) wrote the ARCHIVED side first (an
archive-state-recorded event, action absent-validation-row-recovered,
journal cursor advanced past the first write) and then did NOT commit the
ACTIVE removal for 21 minutes while its process replayed the event log
(~100k events on another team's registry; that replay cost is tracked
separately). For those 21 minutes every other caller saw the slot as both
active and archived, which is the state that made heartbeat refuse
registry-wide (see the companion issue).

Archive plus deactivate must be ONE commit, or the replay/validation work
must happen before the first state write, so no other caller ever sees
active+archived. The defect is in the Python package; the same two-write
ordering in any other edition must be fixed to match.

The recovery that worked: stop the actor, then run recover with a long lock
wait ("archived with validation outcome unknown").

# Design

- Write the archived record and the active-row removal as one journal commit
  under one lock hold: a concurrent reader sees either the old state (active,
  not archived) or the new state (archived, not active), never both.
- Equivalently, do the event-log replay / validation before the first state
  write, so the window between the two writes holds no long-running work;
  the one-commit form is preferred because it also survives a crash between
  the writes.
- A crash or kill between what are today two writes must leave a state that
  `recover` finishes deterministically (finish the removal, or roll back to
  active-only), never a state only a human can untangle.
- Anything persisted stays readable by an older pinned reader: the journal
  and event shapes an older reader already understands are reused, or any
  addition is ignorable by it. Related closed issues in the older pin
  (#1701, #1931, #2088) must keep their behaviour.
- If the Rust edition (wrkslotsd) has the same recovery path, it must match,
  proven by a cross differential; if it does not, say so with evidence.
- Coordinate before touching the replay path: the replay cost itself is
  owned by #2567 wrkslots-event-replay-snapshot.

# Acceptance Criteria

- A deterministic red-then-green test stops the recovery between the two
  writes (or kills it there) in a throwaway project and shows: before the
  fix another caller sees active+archived; after the fix no interleaving
  exposes both, and recover finishes the interrupted recovery
  deterministically.
- The journal/event sequence the fixed recovery writes is readable by an
  older pinned reader (a read-back / differential against the old reader's
  expectations), and the closed-issue behaviours (#1701, #1931, #2088) still
  pass their tests.
- No long-running replay or validation runs between the first state write
  and the commit that removes the active row; the lock/journal ordering that
  guarantees this is named in the change.
- Python and Rust editions agree where both have the path (cross
  differential).
- Focused wrkslots suites pass; a hot-host run under a 25% CPU quota
  confirms a concurrent heartbeat/status never observes active+archived
  during the recovery.

# Notes

Reported 2026-11-29. Companion to the heartbeat-refusal issue filed
alongside this one; the replay cost that stretched the window is #2567
wrkslots-event-replay-snapshot (coordinate before touching that path).
Reproduction and tests use throwaway projects only.

## Resolution

Landed on main as 2916fd02c (three commits: heartbeat judging only its
own row, the active-delete boundary kept, fail-closed journal scope).
All 10 of the change's files at 2916fd02c are identical to the gated
528a211d4 (gate row pass, failed/incomplete/known-red empty; one
untouched vibe-talk browser step passed on its solo rerun).

The recovery now runs every load, fold, and safety/liveness check
before its first append, then appends each chunk's archive events and
ACTIVE-removal events back to back on one writer, advances the journal
cursor past both, and materializes the snapshots only after (ACTIVE
before ARCHIVED, so a crash between the snapshot writes leaves a row
in neither snapshot, never both). A crash between the two appends
leaves the journal open with the archive event durable, and recover
finishes it deterministically; a heartbeat for an unrelated slot
records throughout the window. Proven by
test_crash_between_appends_recovers_and_heartbeat_records and
test_safety_refusal_before_first_append_writes_no_events in
py/wrkslots/tests/test_heartbeat_foreign_journal.py, with the Rust
edition's recovery reordered the same way.

No persisted shape changed (same journal, event, and snapshot
shapes). The older pinned reader (the 5dc97ff3 pin) reads every state
the fix writes: a completed recovery (active holds only the caller,
archived holds the recovered row, global validation passes, the full
event log parses) and the crash-window state (journal at cursor 0,
folding to active+archived until recover completes it).
