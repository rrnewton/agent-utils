---
title: 'local-ci-hub-wire-fetch-overall-deadline: progressing trickle bounded only by declared_len lines times the per-line deadline'
status: open
priority: 3
issue_type: task
assignee: mu-rustport
labels:
- local-ci-hub
- rust-primary
created_at: 2026-11-29T09:03:00-05:00
updated_at: 2026-11-29T09:03:00-05:00
---

# Description

Follow-up from the #2537 fifth review. Wire `fetch` now refuses missing chunk data and more than three consecutive empty chunks, so a stream that makes no progress is cut off. But there is still no overall deadline: a plugin that makes minimal progress (for example one byte per chunk, just inside each per-line deadline) can keep a fetch alive for roughly `declared_len` lines times the 30 s per-line deadline. Nothing is ever returned unverified — bytes are only yielded after the end-of-stream digest check — so this is an availability bound, not an integrity hole.

# Design

The wire contract needs a minimum-throughput term before the client can enforce an overall deadline without refusing legitimate slow plugins: for example a negotiated floor such as at least one non-empty chunk of at least N bytes (or end/abort) per request-deadline window, with the overall fetch deadline derived from `declared_len` and that floor. The term belongs in `common/docs/local-ci-hub/ci-hub-store-wire-v1.md` (or its successor) first; the client then enforces exactly that term and poisons the session when it is violated.

- Do not invent a throughput floor in the client alone: a compliant plugin sending small chunks slowly would be refused outside the contract.
- The empty-chunk no-progress cap stays as the current behaviour for zero-byte chunks.
- When the contract term exists, surface the derived deadline in fetch refusals by name and test both sides of it (a trickle at the floor completes; below it refuses and poisons).

# Acceptance Criteria

- The wire contract states the minimum-throughput (or equivalent overall-deadline) term, and the conformance fixtures cover it.
- The Rust client enforces exactly the contracted term with a named, poisoning refusal; a fetch at the floor still completes and verifies.
- Focused crate tests and the gate's selected checks pass.

# Notes

Number #2560 pre-assigned by the coordinator during the #2537 review rounds (2026-11-29). S4 (#2537) lands with the empty-chunk no-progress cap only.
