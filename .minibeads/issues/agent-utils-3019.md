---
title: 'agentctl-digest-ledger: keep a best-effort ledger of digest sends so its delay can be measured'
status: closed
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-13T09:20:37+00:00
updated_at: 2026-12-13T09:53:55+00:00
closed_at: 2026-12-13T09:25:54+00:00
---

# Description

[spacecraft-preview] Follow-up to the closed #3014 agentctl-notice-digest,
from measuring its first hours. The digest effect could only be described,
not priced: `due_at` exists only on a pending notice and is deleted when
its digest is queued, the queue item keeps no notice keys or due times
(only the batch ID, a hash of the keys), the watcher report and state are
current snapshots, and the log prints each episode signature once per
process. So due-to-delivered median and p90, urgent latency, key-level
duplicates after send, and the withdrawn count are all unmeasurable from
the records kept. A notice withdrawn before its digest never reaches a
queue at all, which censors the delivered side.

# Design

An append-only, best-effort ledger of digest sends in the watcher state
directory, plus a row for an unsent notice withdrawn. No new service, no
reader, no message bodies: the row is the record a measurement joins to
the queue by message ID. Best-effort is the stated contract, with its
holes named below, not at-least-once.

- Layout follows the precedents: `delivery-notices.json` puts a watcher
  ledger in its own file beside the state, which no older watcher opens,
  and the chat latency archive keeps one JSONL per day in a directory of
  its own, pruned after 90 days. This is `digest-ledger/<UTC day>.jsonl`
  in the watch state directory — a growing collection in its own
  directory, private (0700, files 0600), day files older than 90 days
  removed on the next append. An unrecognised file there is left alone.
- A `digest` row, written only once a send has returned an outcome:
  schema, recipient, the batch `message_id`, the queue `outcome`,
  `queued_at`, `min_notice_interval_seconds`, and one entry per notice
  and status page still in the batch, each its dedupe `key`, `due_at`, and
  `urgent` flag. Keys are the code's own identities — `agent:kind:since`
  with any idle level, and a status request's agent, heading hash, and
  page count — so no detail, verdict, heading, or body text is kept. A
  notice an older watcher owed has no `due_at`, and the row says null
  rather than inventing one from its clock. `urgent` is the #3014
  classification, which a blocked agent held by its once-per-window bound
  still carries. `outcome` does not name the queue attempt: the attempt is
  not returned through the notifier, a copy requeued past a failed one
  says only `requeued-after-failed:<outcome>`, and `already-queued`,
  `already-delivered`, and `cancelled` name no attempt either, so a reader
  joins the queue item by probing `message_id` and that ID with `-r1`,
  `-r2`, and `-r3` rather than this widening the notifier for a measurement
  join. `queued_at` is the watcher clock of the pass that recorded the
  outcome, the same clock as `due_at` and `last_notice_at`: the queueing
  pass for a fresh queueing, but the replay pass for `already-queued`,
  `already-delivered`, or `cancelled` (an expired or cancelled copy), not
  the original queueing, and a `cancelled` row is not a queueing in that
  pass at all. Wall queueing and delivery are the queue item's own stamps.
- A `withdrawn` row per unsent notice or status page removed before a
  digest carried it, with its recipient, `withdrawn_at`, the interval,
  the same notice entry, and a `reason`: `episode-ended`,
  `status-request-closed`, `status-requests-unconfigured`, or
  `agent-unregistered`. Every removal site goes through the same helper,
  so no path's share is singled out, subject to the best-effort holes
  below.
- The ledger never blocks a digest. The batch is persisted and queued
  exactly as #3014 has it; a ledger append that fails afterwards leaves
  the send's outcome standing, and the failure is logged, kept in watcher
  state as `digest_ledger_error` until an append succeeds, and, for a
  digest, named on its report row — but that row is lost for good, because
  state still clears the notices. A send that errors writes no digest row
  for that attempt (the redirected manager copy below included).
  `--check-only` and a watcher with no state directory write no ledger.
- The contract is best-effort, not at-least-once, because the state and
  the ledger are two files; no write-ahead log is in scope for these small
  windows. Each append is one write under the watcher's state lock, synced
  with its directory, and a torn last line from a crash is closed off
  before the next row so it cannot swallow it; a reader skips a line that
  does not parse. At-least-once holds only for the append-to-save window:
  once an append has synced, a crash before the end-of-pass state save
  leaves that row, and the replay may add another rather than lose it. A
  measurement keeps the earliest row per `message_id`, not just a
  distinct-ID count, because a replay after some notices were withdrawn
  can add a later row under the same ID listing fewer notices, with a
  later `queued_at` and an `already-queued`, `already-delivered`, or
  `cancelled` outcome, beside withdrawn rows for keys the queue item
  actually carries. The holes outside that window: a crash after the queue
  accepts a batch but before or during its append leaves no row if every
  notice is withdrawn before the replay flush (episode end,
  unregistering, a closed request) — the empty batch is dropped and
  withdrawn rows stand instead, lost and misclassified — and only a
  remainder row if some are; a failed append loses its row for good, as
  above; a `--check-only` run while the watcher is stopped withdraws
  pending notices and pages in memory, appends nothing, and saves that
  state unconditionally, so it consumes those withdrawals unrecorded; and
  a manager batch whose send errors after reaching the manager's queue is
  redirected, with only the coordinator copy ledgered. Withdrawn rows have
  no ID, so a crash replay may repeat one with a different `withdrawn_at`
  or `reason`, or not at all (the agent re-registered, the request
  reopened): a key can appear withdrawn twice, or withdrawn and in a
  digest, and key-level dedupe is no clean fix, because a status key can
  legitimately recur after the status pages are cleared on unconfigure.
  Withdrawn counts are approximate across a crash.
- Editions: `watch-agents` is Rust-only and the Python edition refuses
  it, so there is no Python half and no differential. The ledger is
  harness-neutral watcher state; no harness cell changes, and the matrix
  says so beside the digest.

Rejected: due times and keys on the queue item, which would widen the
queue schema both editions read for a watcher-only record, and would
still miss a withdrawn notice; one ever-growing JSONL file, whose
retention would rewrite the whole ledger; a reader or report command,
which nobody has asked for and a measurement script does not need.

# Acceptance Criteria

- A digest send writes one row with the exact recipient, message ID,
  outcome, queued time, interval, and each notice's key, due time, and
  urgent flag, a status page and an older notice's null due time
  included, and no body text anywhere in the file.
- An urgent notice that bypasses the interval writes its row with the
  urgent flag set and the routine line it carried unset.
- A failed digest writes no row and its retry writes one; a notice
  withdrawn when its agent recovers writes a withdrawn row naming the
  reason, and nothing is sent.
- A ledger that cannot be written blocks no digest: it is queued, the
  failure is on the report row and in state, and the next successful
  append clears the state error.
- Retention: a day older than 90 days is removed on append, the boundary
  day and an unrecognised file are kept, and a torn last line does not
  swallow the next row.
- Help or user guide and the harness support matrix state the ledger in
  the same commit, and the module, guide, and this issue alike state the
  best-effort contract: at-least-once only for the append-to-save window,
  the earliest row per `message_id`, probing `message_id` and `-r1` to
  `-r3` because `outcome` names no attempt, the replay-pass `queued_at`
  of a `cancelled` row, every hole above, and withdrawn counts approximate
  across a crash.

# Notes

[spacecraft-preview] Filed as a new issue rather than reopening #3014
agentctl-notice-digest, which is closed and delivered; this is the
record its measurement found missing, not a remainder of its design.

## Resolution

[spacecraft-preview] Delivered as designed in
`rs/agentctl/src/agent_watch/digest_ledger.rs`: a `digest` row only once a
send has returned an outcome, a `withdrawn` row from every removal site
(episode end, status request closed or unconfigured, agent
unregistered), per-UTC-day JSONL in `digest-ledger/` beside the watcher
state, 90-day retention, torn-line-safe synced appends, and a failure
that blocks no digest and stays in the log and `digest_ledger_error` in
state, a digest's on its report row too. The shipped contract is
best-effort, not at-least-once: at-least-once only once an append has
synced and a crash lands before the end-of-pass save, where a replay may
add a later, smaller row under the same `message_id`, so a measurement
keeps the earliest row per `message_id`. Outside that window a crash
after the queue accepts a batch but before or during its append loses the
digest row outright if every notice is withdrawn before the replay flush
(the empty batch dropped, withdrawn rows instead) and leaves only a
remainder row if some are; a failed append loses its row for good; a
stopped-watcher `--check-only` run consumes withdrawals unrecorded and
saves that state; and a manager batch that errors after reaching the
manager's queue is redirected with only the coordinator copy ledgered.
Withdrawn rows have no ID and may repeat with a different time or reason,
not recur, or sit beside a digest row for the same key, and a status key
can legitimately recur, so withdrawn counts are approximate across a
crash. `outcome` names no queue attempt — not `requeued-after-failed`,
`already-queued`, `already-delivered`, or `cancelled` — so a reader
probes `message_id` and `-r1` to `-r3`, and `queued_at` on an
`already-queued`, `already-delivered`, or `cancelled` row is the replay
pass, a `cancelled` row not being a queueing in that pass at all. The
module and user guide state the same contract, and help and the harness
support matrix name the best-effort ledger, in the same commit;
`watch-agents` is Rust-only, so no Python half or differential moves.

Unverified: the seven new Rust tests (exact digest row, urgent bypass,
failed-then-retry, withdrawn on recovery and on unregistering, ledger
failure, retention and a torn line) were not compiled or run, because a
validation gate was running Cargo on this host and this lane was told to
run no Cargo beside it, and no test exercises crash replay, the holes
above, or `-rN` probing — those are the documented contract, not tested
behaviour. Evidence run here: `rustfmt --check` on the touched Rust files,
and the issue-number, client-name, and documented-defaults checks, all
clean; the issue-parse check builds its pinned reader with Cargo, so it
waits with the Rust tests. The landing gate must compile and run both.
