---
title: 'local-ci-hub-s4-writers-connectors: ledger append, spool, git publish connector, wire v1 subprocess connector'
status: open
priority: 1
issue_type: task
assignee: mu-rustport
labels:
- local-ci-hub
- rust-primary
created_at: 2026-11-28T20:48:00-05:00
updated_at: 2026-11-29T10:07:26-05:00
---

# Description

Slice S4 of the #1365 parity plan. The Rust edition is read-only today: `GitStore::append` refuses ("git publication (spool, flock, ancestry ack) is runner work"), there is no `ledger append`, no spool, and neither the local-filesystem nor the subprocess connector of the `ci-hub-store-wire/v1` contract has an implementation (the contract and its 13 conformance fixtures are already normative in-tree). The Python edition's local writer has its own known gap: `[ledger] publish = git` has no push code behind it.

This slice makes the Rust edition a writer under the same authority rules the read side already mirrors: append-only, conflict-refusing, ACK only on fetched-ancestor proof, crash-safe spool semantics, and no verdict-semantics change anywhere (every previously gated verdict and digest fixture stays byte-identical).

# Design

- `ledger append`: read typed events (file or stdin), validate envelopes exactly as the fold does, refuse byte-different reuse of an event id, treat byte-identical re-append as idempotent. Default store is the configured fan-out's primary (see proof roles in the wire contract).
- Spool: per-authority spool files under the configured state dir; entries drop only after the connector ACK proves the event is an ancestor of the fetched authority head; a crash leaves entries to be re-driven on the next append, never silently dropped.
- Git publish connector: same-directory flock around fetch + commit + push of shard files, append-only verification of the fetched tree before writing (non-prefix histories refuse by name), one commit per publish batch, ACK only after the post-push fetch shows the commit as ancestor.
- Local-filesystem connector and subprocess connector implementing `ci-hub-store-wire/v1` (handshake with version/capability negotiation, ProofRoles per store, fan-out with per-store independent-ACK semantics and fatal-opacity rules), passing the in-tree conformance transcripts.
- Writers emit `profile` and `selection_mode` at the TOP level of every `run.result` row they construct, so no reader must restore a full row to filter (additive fields; registry formats stay readable by older pinned readers).
- Concurrency proofs in tests: two writers racing on one authority, crash between spool and ACK, connector outage mid-fan-out (partial ACK never reads as success).

# Acceptance Criteria

- Append→publish→receipt loop works end to end in a toy repository with the git connector: a row appended by the Rust binary qualifies through `receipt verify` after publishing.
- The wire v1 conformance transcripts (13 fixtures) pass for the subprocess connector; the local connector passes the same suite as the git connector.
- Duplicate append is idempotent; conflicting reuse refuses by name; a non-append-only remote history refuses by name; ACK is never reported before ancestry proof.
- Every written `run.result` row carries top-level `profile` and `selection_mode` (fixture-pinned).
- No verdict, digest or fold fixture changes verdict; focused crate tests, `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` pass; the gate's selected checks pass.

# Notes

Slice S4 of the #1365 campaign; number pre-assigned by the coordinator (2026-11-28). Sequenced after #2469 per the parity plan's re-ordered slices. The producer-side run engine that will use these writers is S5.

## Landed stack (this issue remains open)

Landed on main 2026-11-29 as the seven-commit stack 3389af997 (writers and connectors) through f31708b14 (sixth-review folding), after six cold-review rounds and a full gate whose only reds were three untouched steps, each green on the exclusive solo rerun. The Rust edition now writes: `ledger append` spools first (durable, grouped by validated team/host/month with unambiguous batch names) and fans out; the git publish connector flocks its dedicated checkout, byte-merges append-only, verifies staged and committed blobs, and drains the spool only after a fresh fetch proves ancestry; the local-filesystem connector and the subprocess connector speak wire v1 with negotiated bounds (hard 64 MiB line ceiling), per-event acks verified by id, deadlines on read and write, and poisoning on every protocol error. Crash and race behaviour is fixture-proven end to end: real process kills between commit and push and between push and proof, a genuine non-fast-forward injected between fetch and push, same-checkout flock serialization, and a two-checkout race, all exactly-once. Follow-ups filed, deliberately not in this slice: #2542 (one poison spool group refuses every group), #2543 (per-call git timeouts under the flock), #2560 (an overall wire-fetch deadline needs a minimum-throughput term in the contract first). Named non-mirror point kept from the reviews: none in behaviour — the writers mirror the authority's semantics as gated; the deployment config gained `publish.lock_wait_seconds` (additive; older binaries refuse configs naming it).

Remaining before this issue can close, checked literally against the Acceptance Criteria above on 2026-11-29:

- The 13 frozen wire transcripts are well-formedness-checked (`wire_transcripts_are_well_formed`) and a scripted plugin exercises the client operation-by-operation, but no harness replays the frozen transcripts themselves against the subprocess connector yet.
- The local and git connectors have overlapping contract tests, not one shared parameterized conformance suite run against both.
- No S4 writer constructs `run.result` rows from run metadata (that is the S5 run engine), so the top-level `profile` + `selection_mode` writer duty is currently proven only on supplied rows that already carry them, not fixture-pinned on a writer-constructed row.

Everything else in the Acceptance Criteria is landed and gated as above. Close this issue only when those three evidence items land (or the coordinator records them as superseded by the S5 acceptance).
