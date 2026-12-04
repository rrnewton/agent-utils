---
title: 'wrkslotsd-event-snapshot-rust-writer: the Rust edition resumes the Python-written event snapshot but never writes one'
status: open
priority: 3
issue_type: feature
created_at: 2026-12-04T02:10:00-05:00
updated_at: 2026-12-04T02:10:00-05:00
---

# Description

Stage 1 of #2705 taught the Rust edition (`rs/wrkslotsd/src/replay.rs`)
to resume its replay summary from the Python-written
`SNAPSHOT.<machine>.json`, with the same advisory trust model (self-hash,
per-file identity sweep, tip digest, any defect falls back to a full
replay). The Rust edition has no snapshot writer: after a wrkslotsd
append, no Rust code freezes the fold, so a registry written only by
wrkslotsd never gains a snapshot and every Rust summary pays a full
replay. Today that costs nothing in production — every wrkslotsd writer
command is fixture-only until the wrkslotsd writer cutover, and Python
is the only production writer — but at cutover the missing writer
becomes the original #2705 symptom on the Rust side: snapshots silently
never appear. This follow-up is tied to that cutover (liaison 1725,
which amended #2705's acceptance to Python writes / Rust resumes).

# Design

Port the Python writer (`_write_event_snapshot` in
`py/wrkslots/cli.py`) to the wrkslotsd append path
(`append_event` in `rs/wrkslotsd/src/ensure_states.rs`, which already
loads and verifies the full chain before appending):

- Config digest: reproduce `_snapshot_config_digest` exactly, which
  needs `worktrees_image` and `worktrees_image_state` carried in the
  Rust `Cfg` (today absent), plus the derived Eden mount root
  (configured value, or the per-host default keyed by machine and the
  root hash). A snapshot whose digest the Python reader cannot
  reproduce is silently unusable by Python, so the differential below
  is the proof, not the code reading.
- Fold serialization: emit the schema-1 fold object byte-compatibly —
  active records as `[slot, record]` pairs, archive records, and the
  three companions. The pending-operations companion needs the journal
  objects themselves; the Rust replay state retains only their
  digests, so retain the journal value in `PendingOperation` (or fold
  the companion from the verified chain at write time, in log order,
  through the same rules as `_fold_pending_event`).
- Write rules as amended by #2705: only under the registry lock, only
  a completely verified fold, the threshold checked before O(N) work,
  the atomic beside-fsync-replace write, and the oversize warning
  instead of a silent skip. Respect the same refusals the resume side
  enforces (a fold with quarantined records is never frozen by this
  writer unless the format learns to carry them identically).
- Resume compatibility both ways from day one: the existing Rust
  resume must serve a Rust-written snapshot, and the Python resume
  must serve it too, byte-identically.

# Acceptance Criteria

- A snapshot written by wrkslotsd after an append resumes in Rust and
  in Python with byte-identical derived state, pending map, holds and
  release events, proven by cross-edition differential tests in both
  directions (including a prove-it-was-served tamper check).
- A snapshot written by wrkslotsd with a mismatched configuration
  falls back in both editions, and a corrupt, touched or behind-tip
  snapshot falls back in both.
- The write fires on the real wrkslotsd append path under its locks,
  names the oversize case instead of skipping silently, and the
  existing wrkslotsd and Python snapshot suites pass.
- No change to the event format, the snapshot schema, or any file
  inside `EVENTS.<machine>/`.

# Notes

Filed 2026-12-04 by mu-eventscompact from the #2705 cold review
(MUST3 analysis) and liaison 1725's ruling (option B: Python writes /
Rust resumes for #2705; the Rust writer tied to cutover). Unstaffed
until the wrkslotsd writer cutover is scheduled. Related: #2705
(events replay cost and compaction), #2567 (snapshot), #2039
(scoped-status index).
