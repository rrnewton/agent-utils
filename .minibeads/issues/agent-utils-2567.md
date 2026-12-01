---
title: 'wrkslots-event-replay-snapshot: every subprocess call replays the whole event log'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-29T11:00:00-05:00
updated_at: 2026-11-30T22:17:00-05:00
closed_at: 2026-11-30T22:17:00-05:00
---

# Description

Every wrkslots subprocess call replays the whole per-machine event log
(`EVENTS.<machine>/`) from the first event to the tip before it can answer.
On a registry with ~100k events (102,295 event files) each call costs about
2 CPU-minutes; one validate-cleanup pass spent 2,912 CPU-seconds across its
steps at one call per step. The registry locks are not held during the replay
(longest hold 26 s), so this is a CPU drain rather than a starvation, but
routine calls (status, heartbeat, doctor, adopt, create, release) may all pay
it. Smaller registries (on the order of 2k events) do not show the cost, which
is why it went unnoticed.

What main already has does not cover this: the event memo reuses a validated
replay only within one command, so the next subprocess pays the full replay
again; prevalidated adopt/create paths already avoid loading the log under the
lock, but the replay itself still happens. Related: #1756 (read scans retain
the whole parsed log beside its replay copies), #2353 (heartbeat fallback scan
under lock, closed).

# Design

Add a durable, crash-safe snapshot (checkpoint) of the folded registry state
at event N so a call replays only the events after N:

- The snapshot is written atomically and verified on load (a hash and count of
  the events it covers, plus a schema version). Loading re-checks the covered
  prefix against the log's hash chain before trusting the folded state.
- If the snapshot is stale, corrupt, or from another schema version, the call
  falls back to a full replay and emits a named warning; it never serves state
  from an unverified snapshot.
- Both the Python and Rust editions read and write the snapshot the same way,
  proven by a cross differential over the same log and snapshot.
- The snapshot lives in its own file and adds no field to the event log or to
  any existing state file, so a reader that predates it ignores it entirely
  and behaves exactly as before. The event log itself is unchanged.
- Compaction of the event files themselves is out of scope for v1; it is only
  considered later if it stays reversible and an older reader still works.

# Acceptance Criteria

- A measurement table over synthetic logs of 2k, 20k and ~100k events shows,
  per command (heartbeat, status, doctor, adopt, create, release) and per
  edition that implements it, the CPU-seconds per call and which calls replay
  the full log, with the time split across parse, validate and fold.
- With a valid snapshot present, a call replays only the events after the
  snapshot point; its CPU cost grows with the tail length, not with the full
  log length, and its answers are identical to a full replay.
- A stale, corrupt, or wrong-schema snapshot falls back to a full replay with
  a named warning and identical answers; no call ever serves unverified state.
- The Python and Rust editions agree on the same log with and without a
  snapshot (cross differential), and an older reader that predates the
  snapshot behaves exactly as before on a project that has one.
- Red-then-green tests cover the snapshot write, verify, tail-replay and
  fallback paths; the focused wrkslots suites pass, and a hot-host run at
  CPUQuota 25% confirms the saving.

# Notes

Reported 2026-11-29. The fix must land in the Python package; consumers that
pin an older reader keep working because the snapshot is a separate,
ignorable file (see Design). Measurement uses synthetic logs built with the
project's own event writer (or a read-only copy of a large real log) against
throwaway projects only.

Step A landed on main as fc9f008d5 ("wrkslots: compute event-file identities
once per command"): within one command, event-file identities are computed
once and reused by the prefix-trust passes, and forgotten where the command
itself appends. Contract note: a mid-command external rewrite of an old event
is now noticed on the next command, not mid-command; the log is append-only
and its writers never rewrite an existing file, and `_load_events` still
stats fresh per load, so a rewrite between loads is still refused.

Step B landed on main as 33bf61710 (snapshot) and 0caa43f86 (fix-forward:
every load failure falls back; the write-side verification load no longer
replaces fresher memo folds). Step A landed as fc9f008d5 and Step A2 as
b0794ba55. Measured on synthetic logs from the project's own event writer
(throwaway projects): status at 100k events went from 12.22 user + 6.85 sys
CPU-s (the pinned reader) to 8.65 + 3.05 after Steps A/A2 and 2.83 + 0.77
with a snapshot hit; at CPUQuota 25% the snapshot hit costs 2.49 + 0.68
CPU-s. The pinned reader (an older commit) ran against a project holding a
snapshot and answered byte-identically, never opening the file. What
remains: Rust fold seeding from the snapshot (the Rust fold carries
completed-operation and hold-generation state the format does not hold;
whole-log-current summaries were dropped in review rather than mirror
them unsoundly) - a format-v2 decision, not scheduled here.

## Resolution

Closed 2026-11-30. Landed on main: Step A fc9f008d5 (event-file
identities computed once per command), Step A2 b0794ba55 (verified
prefix trusted without rewalking; fresh listing and tip re-proof under
the lock), Step B 33bf61710 (the verified folded-state snapshot) and
0caa43f86 (every snapshot load failure falls back). Status at 100k
events fell from 12.22 user + 6.85 sys CPU-s (the pinned older reader)
to 2.83 + 0.77 with a snapshot hit, and the pinned reader answered
byte-identically with a snapshot present, never opening the file. The
one remainder, Rust fold seeding, is filed separately as #2638
wrkslots-rust-fold-snapshot-seed.
