---
title: 'wrkslots-rust-fold-snapshot-seed: seed the Rust replay fold from the folded-state snapshot'
status: open
priority: 3
issue_type: task
labels:
- wrkslots
created_at: 2026-11-30T22:17:00-05:00
updated_at: 2026-11-30T22:17:00-05:00
---

# Description

#2567 landed a verified folded-state snapshot (SNAPSHOT.<machine>.json)
that the Python edition writes and serves for tail-only replays. The Rust
edition does not read it: its replay fold carries state the snapshot
format does not hold (completed-operation records used by recovery
binding, and hold generations), so seeding the Rust fold from the
snapshot would not be the full replay's answer. A whole-log summary
shortcut was prototyped and dropped in review for the same reason (it
could not mirror quarantine counts or full-replay refusals).

# Design

- Extend the snapshot format (v2) with the state the Rust fold needs:
  completed operations and hold generations, in the same canonical
  encoding both editions already share.
- The Rust replay seeds its fold from a verified v2 snapshot and folds
  only the tail, with the same verification as the Python load
  (self-hash, schema, config digest, identity sweep, tip digest) and a
  full-replay fallback on any defect.
- Decide at the Rust cutover; until then the Rust edition's full replay
  is the behaviour and this issue changes nothing on disk.

# Acceptance Criteria

- A v2 snapshot written by either edition seeds the other edition's
  fold to answers identical to a full replay (cross differential both
  directions), including logs with held slots, completed operations and
  quarantined records.
- Any snapshot defect falls back to a full replay in both editions;
  older readers keep ignoring the file.

# Notes

Split out of #2567 wrkslots-event-replay-snapshot at its close. Related:
#2567 (the snapshot itself), #2537 (Rust parity).
