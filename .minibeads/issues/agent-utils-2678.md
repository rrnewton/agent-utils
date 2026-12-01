---
title: 'wrkslotsd-history-proof-unindexed-event-hole: the Rust edition trusts an event index tip that a later unindexed event has outdated'
status: open
priority: 1
issue_type: bug
assignee: cl-cleanup
labels:
- wrkslots
- wrkslotsd
- state-lock
created_at: 2026-12-01T10:42:00-05:00
updated_at: 2026-12-01T10:42:00-05:00
---

# Description

[opus 5] Split from the #2497 A1 cold review. An append writes its event file first and then notes it in the event index. That note is advisory: a failed index write is swallowed, and builds older than the index (#2039) never write one. So the index tip can name an event that is no longer the last one.

The Python edition's `_history_tip_proof` now refuses that case (#2497 A1, 34c4de78): the proof is None when the event file after the tip exists. The Rust edition has the same hole in two places in `rs/wrkslotsd/src/recover_validate_write.rs`:

- `history_proof`, the prove-then-recheck proof (#2125): it reads only the index tip and the event file it names. A hold appended without an index note, between the re-check outside the locks and the comparison under them, leaves the proof equal, so the recovery proceeds over the hold.
- `scoped_hold_exists`, the O(1) scoped hold read: it trusts the index's slot entries. A hold appended without an index note is missing from them, so the scoped read reports no hold. (The Python scoped read is gated by `_scoped_status_state`, which requires the tip to equal the event file count.)

# Design

One helper, `proven_index_tip(control, machine)`, reads the index and the event file its tip names. It returns the index only when that event's digest matches and no event file exists past the tip: one lstat per machine, and any doubt is None. `history_proof` uses it for every machine. `scoped_hold_exists` takes its scoped path only on a proven tip; otherwise it takes the existing streamed fold, which reads every event.

# Acceptance Criteria

- An event file past the index tip makes `history_proof` unproven (the locked fallback), and makes `scoped_hold_exists` take the streamed fold, which finds the unindexed hold.
- Unit tests in `recover_validate_write.rs` cover both, and fail without the check.
- The wrkslotsd tests and the Python/Rust differentials for recover-validate-write and recover-absent-validate-rows pass.

# Notes

The fix lands with this issue file; the issue closes once it is on main.
