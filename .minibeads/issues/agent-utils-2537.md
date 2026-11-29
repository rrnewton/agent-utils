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
updated_at: 2026-11-28T20:48:00-05:00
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
