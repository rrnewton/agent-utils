---
title: 'wrkslots-audit-lock-hold: validate the event chain outside the audit shared lock'
status: open
priority: 2
issue_type: task
labels:
- wrkslots
created_at: 2026-11-28T21:12:20-05:00
updated_at: 2026-11-28T21:12:20-05:00
---

# Description

`wrkslots audit` holds a shared lock on the registry ACTIVE subject while it validates the full event history: on one consumer host that is about 95,000 event files plus a 335 MB archive, so the audit's lock hold is linear in the history. That is the same shape #2146 removed from the mutation paths, on the read side: linear work under a lock, against the owner rule that only constant-time work runs while holding one of these locks. Anyone waiting out that hold (a heartbeat, a mutation) is starved for its duration.

Where it lives: the audit scan in `py/wrkslots/cli.py` (the `_cmd_audit_scan` path) already warms the registry read before taking the shared lock, then takes the shared ACTIVE lock and re-validates the whole global state under it.

# Design

Prove-then-recheck, as landed for the mutation paths in #2125: snapshot the registry state under a brief shared lock, validate the event chain outside any lock, and re-check under the lock with the O(1) generation/tip proof (`_history_tip_proof`) before serving the audit from the validated state; if the history moved, redo the outside validation (bounded) or take the ordinary locked path. No new persisted fields.

# Acceptance Criteria

- The audit's measured lock hold on a large synthetic history drops from history-linear to seconds, with the before and after numbers recorded here.
- Audit output is unchanged on the same registry before and after.
- A history that moves between the outside validation and the re-check is detected and handled.

# Notes

Split out of #2146 so its part 2 is not lost when commit 1 closed: commit 1 (the fenced finish wait and the shared remove lock budget) landed as 3aa4349b..82be50d2. This part is unassigned.
