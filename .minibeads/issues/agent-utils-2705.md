---
title: 'wrkslots-events-replay-cost-and-compaction: every step replays the full machine event log; the snapshot that should bound it never gets written'
status: open
priority: 1
issue_type: bug
assignee: mu-eventscompact
created_at: 2026-12-01T18:50:00-05:00
updated_at: 2026-12-12T00:00:00-08:00
---

# Description

Every wrkslots step replays the machine event log from event 1. On the
reporting host the `EVENTS.<host>` directory holds 103,653 files (102,293
on 11-29; the scoped-status index tip read 103,758 and still growing on
12-01), about 2.8 GB, and each step costs about 2 CPU-minutes by the
consumer's ci-hub owner's read. Their validate-checkout cleanup worker
stays disabled until that cost is bounded.

A folded-state snapshot that should bound the cost already exists on
main: `SNAPSHOT.<machine>.json` beside the event log (#2567,
`_load_event_snapshot` / `_write_event_snapshot` in `py/wrkslots/cli.py`).
On the reporting host that file has never been written, so every fresh
Python process pays a full parse, hash-chain verification and fold of
all events, and the Rust edition (`rs/wrkslotsd/src/replay.rs`) has no
snapshot resume at all: `replay_stream_after_count` always loops
`1..=count` through `load_event`. There is no compaction on main: no
code deletes or seals a prefix of the history (the `checkpoint` in
`cli.py` is the unrelated handoff checkpoint). Even where a snapshot is
used, `_stream_prefix_trusted` still lstat()s every prefix file and
`_event_file_names` still lists and sorts every name on every load, and
one command loads the log several times, so the filesystem-metadata
cost stays O(N) per load.

Why the snapshot never gets written on a busy host (code-derived;
measurements in Notes confirm on a copy of the log): the writer's
preconditions in `_maybe_write_event_snapshot` / `_write_event_snapshot`
are near-unsatisfiable exactly where the snapshot is needed.

- The streamed fold (`_states_from_event_stream`) only runs for
  read-only bounded scans (`_replay_stream_wanted` requires the
  retention cap: audit, status, doctor), and those never hold the
  registry lock, so `_maybe_write_event_snapshot` returns at once on
  the `_holds_registry_lock` check. That call site can never write.
- Mutations take the list form (`_states_from_events`,
  `companions=None`): the writer then only proceeds if every companion
  fold is already cached in this process at exactly `(count, tip)`,
  the pending-operations map is empty, and no journal is outstanding.
  A busy host with a cleanup worker almost always has a pending
  operation or an outstanding journal, so it returns.
- Any file identity that is `None` refuses the write. Chain identities
  need every file memo-kept, but a file younger than the 2 s stability
  window (`_EVENT_MEMO_STABLE_NS`) is never kept, and a mutating
  command appends and then reloads, so the tail identity is `None`.
- The first-write threshold (`max(1024, existing // 10)`) is not the
  blocker at 103k events.

Related: #1361 create-provision-unlocked is the remaining provisioning
half of #1123 (76,008 events classified per pass under the
run-population lock). #1361 shrinks what runs under the lock; this
issue shrinks the per-pass replay cost itself, locked or not. The
compaction and persistent-cache proposals in #1123 were recorded there
as deferred, not approved; this issue is that deferred half, now at
103k events and blocking a worker. The two compose; neither fixes the
other.

# Design

Stage 1 (this issue): make the existing snapshot actually bound the
replay cost, in both editions, with no change to the event format.
Stage 2 (separate later change, not this issue): deleting a sealed
prefix. Stage 2 needs the reporting consumer's lead's explicit OK
before any command that deletes events exists on a host, and a
reader-first rollout (below).

Correctness invariant for every change here: the state derived from a
snapshot at count K plus the verified tail K+1..N is byte-identical to
replaying events 1..N in full. The snapshot is never a trust boundary:
its self-hash catches corruption, and load-time verification (the
prefix identity sweep plus the tip digest, whose hash chain covers
every earlier event) makes a stale snapshot fall back to a full
replay. Forgery is not caught (corrected 2026-12-12): a local writer
who re-signs a tampered fold with a fresh self-hash is served, as the
re-signed tamper tests prove — the accepted local-writer trust model,
stated in the code; an unverified or un-re-signed field is never
trusted (the threshold uses only the verified loader). Anything a
reader must judge fresh (process liveness, journal files on disk,
repository existence) is not frozen in the snapshot and is still judged fresh.

Precondition relaxations, and why each stays correct:

- Pending operation present. Today a non-empty pending-operations map
  refuses the write. `_fold_pending_event` is a pure function of
  `(config, machine, event)`: it derives journal paths from event
  payloads and never reads the filesystem or judges liveness (liveness
  is re-judged by callers on every classification). The pending map at
  K is therefore exactly as determined by the verified prefix as the
  registry fold is, so freeze it with the fold instead of refusing.
  What must not be frozen is a fold taken partway through a recovery
  that has not finished replaying; the write only ever freezes a fold
  that completed verification of events 1..K, which is the same
  completeness the registry fold itself requires.
- Journal file outstanding. `ACTIVE.*.journal`, `CREATE.*.journal`
  and `FINISH.*.journal` files are discovered by globbing the control
  directory on every command (`_outstanding_journals`); they are not
  encoded in the snapshot and a snapshot cannot hide one. The
  event-derived pending set is covered by the previous item; the file
  set is independent. Freeze the fold and let journal discovery keep
  working from disk, unchanged.
- Tail file under 2 s old. The stability window guards memo reuse: a
  rewrite inside one timestamp tick could keep a file's identity while
  changing its bytes, so a kept event is only trusted when its change
  time is settled. A snapshot write does not reuse kept bytes: it
  records the identity of a file whose contents were just parsed and
  hash-chain-verified in this load, bracketed by two lstats (the
  streamed path's `after == identity` check). If the file changed
  during the read the identities differ, the entry stays `None`, and
  the write still refuses. A rewrite after the write is caught at load
  by the identity sweep and tip check, which fall back to full replay.
- Companion fold not yet cached. Today the writer takes only companion
  states already folded to exactly this tip and otherwise writes
  nothing. The writer in the list form already holds every verified
  event in memory, so fold the companions from those events through
  the same `_EventFoldSpec.step` code the streamed path uses, in the
  same order, instead of requiring an earlier fold to have cached
  them. Never write a snapshot that omits a companion the loader would
  seed from it: a missing companion cannot be re-derived after the
  prefix is skipped, so computing it is the only correct relaxation.

Rust port (as amended 2026-12-12; the delivered slice is narrower
than this paragraph first designed): `replay.rs` reads the same
`SNAPSHOT.<machine>.json` (schema 1) the Python edition writes and
verifies it (self-hash, machine, config digest, prefix identities,
tip, every prefix envelope), falling back to full replay on any
defect — but only a snapshot exactly at the tip serves, only the
public summary `replay` calls it (no in-repo production caller), the
streamed replay never resumes, and `prefix_revisions` still opens,
parses and canonically hashes every event, so the dominant per-event
cost remains and a late defect repeats the full replay. Since Python
rewrites only past `max(1024, existing//10)` events and the writing
mutation commonly appends afterwards, a settled snapshot is normally
behind the tip, so this does NOT bound the Rust replay cost in
production. The tail resume (snapshot at K plus verified K+1..N
without re-parsing the prefix), its production caller, and the
real-log measurement are unmet and stay open in this issue (below);
they are not implemented by the Python-write change and must not be
read as delivered by it. The config digest
(`_snapshot_config_digest`) is differential-tested, not proven exact
for every spelling: no image, one- and multi-entry `eden_backing_repo`
lists, and a sorted multi-entry map match; an unsorted map may
mismatch (Python insertion order against an order that depends on
serde_json `preserve_order`, which wrkslotsd does not declare), which
safely falls back to full replay rather than serving wrongly. A Rust
snapshot writer is #2781 wrkslotsd-event-snapshot-rust-writer.

Cheaper per-event costs (no behaviour change):

- The prefix trust sweep stays: the tip digest alone does not detect a
  mid-prefix rewrite (the tip file's own digest does not recompute
  earlier files), so every prefix file's identity is still checked.
  Make the sweep cheaper, not weaker: one `os.scandir` pass collecting
  names and identities together instead of a listdir, a sort, and a
  per-path lstat join per load, in both editions where the shape fits.
- List event names once per command and reuse the listing wherever the
  existing memo already proves it current (the #2567 rules); count the
  loads per command before and after so the repetition cost is
  measured, not assumed.
- Keep the streamed folds and in-process memos as they are; they are
  not the remaining cost.

Reader skew: Stage 1 adds no event field and no file inside
`EVENTS.<machine>/`. The snapshot lives at the control top level, but
it is NOT ignored by every vintage (corrected 2026-12-08): only
pre-#2567 readers never look at it. A pinned post-#2567 Python reader
does, and its schema-1 deserializer already accepts the non-empty
pending map and young-tail identities the relaxed writer now produces,
so on rollback it may resume the new-domain snapshot rather than
replay in full. That is safe only because schema, key sets and event
bytes are unchanged, which the older-reader test pins; a real
pre-change checkout was also probed (Notes). This is the #1124
lesson: both editions validate events with exact key sets, so any
new persisted event field bricks a pinned older reader on every command sharing the registry. Stage 2 (deleting events
1..K) is not skew-safe — both loaders require sequence 1..N contiguous
from `previous = 0*64` and an older reader on a compacted log refuses
with a gap error — so Stage 2 ships readers that accept a snapshot
anchored at K plus a tail from K+1 to every pin first, and only then
enables deletion, sealed beside the log, fsynced, atomically switched,
and re-verified against a full replay before any file is removed.

Operator surface for Stage 1: no new command. Snapshot writes stay
automatic under the registry lock on the existing mutation paths, with
the threshold unchanged; `doctor` keeps a full-verify path that
ignores the snapshot. Stage 2's explicit operator command, its lock,
and its refusal conditions are designed in the Stage 2 change, after
the consumer lead's OK.

# Acceptance Criteria

- UNMET, stays open (2026-12-12): on a copy of a real 103k-event log,
  the before/after cost of a cold `status`-class read and of a
  mutating command is recorded in Notes, split by load, validation,
  per-event parse/hash, fold, sort and filesystem metadata, for both
  editions. Only the synthetic measurement in Notes exists; the real
  after-change log was not run in either edition, and this issue does
  not close on the synthetic result.
- UNMET, stays open (2026-12-12): the Rust replay cost is bounded in
  production — a behind-tip snapshot resumes as the fold at K plus
  the verified tail K+1..N without opening, parsing or hashing every
  prefix event, on a production caller (not only the public summary
  `replay`, which has no in-repo production caller), measured before
  and after. The delivered at-tip-only, full-envelope summary slice
  meets none of that; bounding the cost in both editions remains the
  design, with the Python half delivered and this half open.
- A snapshot is written on a busy-host fixture (pending operation
  present, journal outstanding, tail file under 2 s old, companion
  folds not previously cached) by the mutation paths that hold the
  registry lock.
- Differential test per relaxation, in both editions where the path
  exists: with a pending operation present, with a journal file
  outstanding, with a tail file under 2 s old, and with no companion
  fold previously cached, snapshot-plus-tail derivation is
  byte-identical to a full replay (derived state, pending map, holds
  and release events compared whole). A rewritten prefix file and a
  rewritten tail each make the snapshot fall back to a full replay,
  never a wrong fold.
- Cross-edition differential, delivered slice only (at-tip Rust
  summary; the tail/production criterion above is the rest): a
  snapshot written by the Python edition at the tip resumes in the
  Rust summary with byte-identical results, a snapshot with a
  mismatched config digest falls back in both, and Rust never serves
  a prefix whose envelopes, kinds, journal operations or revisions
  its full replay refuses (a completed `create-eden` included).
  (Amended 2026-12-04,
  liaison 1725: Python writes, Rust resumes — the directions that
  exist in production. A Rust snapshot writer is follow-up #2781,
  tied to the wrkslotsd writer cutover.)
- A pinned older reader: pre-#2567 never looks at the snapshot; the
  loader before this change (post-#2567) resumes a busy-host schema-1
  snapshot (pending operation, outstanding journal, young tail) with
  the same state and pending map, and no event byte changes.
- No event file, event field or `EVENTS.<machine>/` entry changes in
  Stage 1; the existing wrkslots suites (Python and
  `cargo test -p wrkslotsd`, under the local no-sudo test rules) pass.
- Stage 2 (any deletion of event files) is not implemented here and
  does not land without the consumer lead's explicit OK and the
  reader-first rollout above.

# Notes

Filed 2026-12-01 by mu-eventscompact (Step 0, directed by the lead
coordinator). Measurements (2026-12-01, this host, load average
141-174 of 316 threads — busy, not hot-load): the reporting host's
`EVENTS.<host>` was copied read-only once (103,842 files, 2.8 GB;
first-2,000 mean 3,035 bytes per file, overall mean about 27 KB —
later state events are far larger than early ones) and both loaders
were profiled on the copy. Python edition, per cold pass over all
103,842 events: list, sort and name-validation 0.13 s; full verify
(open, JSON parse, exact keys, SHA-256 chain) 64 s cold and 49 s with
a warm page cache, about 0.5 ms per event. The cProfile split of the
49 s: JSON decode about 19-26 s, digest re-encoding
(`json.dumps` about 18 s plus SHA-256 itself 1.7 s) about 20 s, file
open/read about 4.5 s; the first 5,000 (small) events verify in
0.47 s, so per-event cost tracks payload size. Filesystem metadata
alone: a per-path lstat sweep of all 103,842 files is 1.08 s, a single
`os.scandir` names-plus-stat sweep is 0.30 s, listdir-plus-sort alone
0.03-0.13 s — so a snapshot resume that keeps today's per-file lstat
sweep still pays about 1.1 s per load, and the scandir shape cuts
that to about 0.3 s. The registry fold over parsed events was not
isolated in this pass; verification dominates it (at 76k small events
#1123 measured a cold fold of about 1.2 s against a 5.5 s cold
verify). The consumer's about-2-CPU-minutes per step is consistent
with two to three such passes plus folds per command on a loaded
host. Rust edition (debug build, unoptimized — a floor, not a
release number): `wrkslotsd rebuild` on the copy ran 445 s and then
refused at event 103,358 of 103,842 with `operation-progress-recorded
payload.operation is not a known operation: "create-eden"` — the
Rust `JOURNAL_OPERATIONS` list does not know the Eden create
operation the Python edition writes, so today the Rust replay cannot
replay this production log to its tip at all; the per-event debug
cost to that point is about 4.3 ms. A release-build replay number is
unmeasured and not claimed here. The after-Stage-1 numbers go in
this section when measured; the copy is deleted at wind-down. The
snapshot-never-written diagnosis above is
code-derived from `_maybe_write_event_snapshot`,
`_write_event_snapshot`, `_replay_stream_wanted` and
`_memoize_verified_event` in `py/wrkslots/cli.py` and from the absence
of any snapshot code in `rs/wrkslotsd/src/replay.rs`; the live host
carries `EVENT-INDEX.<machine>.json` but no `SNAPSHOT.<machine>.json`.
Related: #1123, #1361, #1124 (journal reader extension slot; the
exact-key flag-day lesson), #2039 (scoped-status index), #2567
(snapshot), #2468 (resumable folds), #1931 (streamed folds).

Amendment (2026-12-04, liaison 1725, after the cold review of the
Stage 1 implementation): the cross-edition acceptance above now
reads Python writes, Rust resumes, instead of both directions. The
reason is that every wrkslotsd writer command is still fixture-only
until the wrkslotsd writer cutover, so Python is the only production
snapshot writer and a Rust writer would have no production caller; it
also needs the config digest ported (the Rust `Cfg` does not carry
`worktrees_image` / `worktrees_image_state`) and pending journal
objects the Rust replay state does not retain. The Rust writer is
follow-up #2781 wrkslotsd-event-snapshot-rust-writer, tied to that
cutover. After-Stage-1 measurement, synthetic fixture only (the
consumer log was not copied again): a writer-built log of 20,001
events replays cold in 1.317 s and snapshot-served in 0.164 s with 0
event parses and byte-equal state; its snapshot is 2,100,859 bytes.
The full-size synthetic snapshot size and CPU-time read go in this
section from the step-36 run.

Delta-review fixes and measurement (2026-12-08): the unverified
count hint is gone (the threshold uses only the bounded, no-follow
verified loader, so a forged high count or deeply nested JSON cannot
suppress rewriting); one chain's bracketed identities are never
cleared at the 131,072 memo cap; Rust checks the ported config digest
(differential-tested against Python including a worktrees-image
configuration), loads every prefix envelope and refuses unknown
kinds, journal operations (completed `create-eden` included),
revision breaks and duplicate fold records, saving only payload
transition re-application on that summary path, which still has no
production caller. A real pre-change (post-#2567) checkout probed
against a busy-host snapshot resumed it with 0 event parses and the
same pending map, confirming the corrected skew claim above.
Synthetic 103,842-event log (small held/released/progress events,
chain extended directly after 36,944 writer appends; no consumer
data): cold full replay 5.807 s wall / 5.774 s CPU,
threshold-crossing locked write 6.612 / 6.573 s, locked
below-threshold list read 6.600 / 6.566 s (mutations still load the
log, plus the verified threshold check), snapshot-served 0.632 /
0.629 s with 0 parses and equal state; snapshot 10,904,408 bytes of
the 67,108,864 cap, mostly identities. NOT measured: a copy of the
real 103k log in either edition after the change — the earlier copy
was deleted, locating and copying the live 2.8 GB registry again was
not authorised for this step and carries private slot data, so the
real snapshot size (whole release events and archives included),
status/mutation split by phase, and Rust numbers remain unrun. The
synthetic size cannot prove the real fold fits the cap; oversize now
warns by name instead of skipping silently.

Review fold (2026-12-12): the verified Python snapshot load is now
memoized per command scope, keyed by the snapshot file's identity,
so the cold list read, the writer's threshold check in the same call,
and every later below-threshold locked read parse, hash and
deserialize the snapshot once in total (parse-count test, never wall
time). Reuse revalidates the snapshot identity, fresh event names,
every prefix identity by scandir (not the remembered-prefix
shortcut) and the tip digest, copies the fold, is forgotten by this
scope's own appends, and refuses a prefix touched while no lock was
held on reacquire. The forged-snapshot and exact-config-digest
claims above are corrected/qualified, with multi-entry list and
sorted-map digest differentials added. Acceptance is amended to say
plainly that the Rust tail resume, its production caller, and the
real 103k after-change measurement in either edition are unmet:
this issue stays open for them, and landing the Python busy-host
write plus the at-tip Rust summary does not close it.
