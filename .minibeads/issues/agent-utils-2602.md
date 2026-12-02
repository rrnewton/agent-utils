---
title: 'abort-create-owner-proof: let the lane that owns a refused create abort it, with the journal owner as the proof, scoped to --abort-create only'
status: closed
priority: 2
issue_type: bug
assignee: mu-wshooks
labels:
- wrkslots
created_at: 2026-11-30T17:05:00-05:00
updated_at: 2026-12-01T22:28:31-05:00
closed_at: 2026-12-01T22:28:31-05:00
---

# Description

`wrkslots recover --abort-create` rolls back a create that never finished. Its actor proof today: the command captures the process named by `--coordinator-pid` and requires that process to be the caller or in the caller's ancestry.

A lane that starts a create from its own terminal session does not have the coordinator in its ancestry: the coordinator launched the lane as a separate session, not as its child process. When such a lane's create is refused (for example, a post-provision hook fails and the slot is left for inspection), the lane cannot clean up its own refused create. The coordinator has to run the abort.

The create journal already records everything a narrower proof needs: the `owner` (a process identity: pid plus start ticks/generation) that the create was started with, and the `coordinator_lease`. The abort path never consults the recorded owner today.

# Design

Accept the journal's recorded owner as an alternative actor, scoped as narrowly as possible:

- Only for `--abort-create`, only for a create journal, and only while that journal has no durable ACTIVE row (the abort path already refuses when a row is durable).
- The caller supplies `--owner-pid`. It must match the journal's recorded owner process identity exactly: same pid and same start ticks (generation). A reused pid with different start ticks does not match.
- The caller process must be that owner process itself or one of its descendants, using the same caller-ancestry check that release and heartbeat already use for owners.
- This proof unlocks nothing else. Resuming a create, `--abort-import`, removal, and every other recover mode keep requiring the coordinator actor exactly as today.
- The existing coordinator path stays as the fallback, including for the case where the owner process has already exited.
- No new persisted field, file or event kind: the owner identity is already in every create journal. Mirror the proof in the Rust edition if that edition executes abort-create; if it only classifies or replays, say so in the change and keep the behaviour in the edition that executes it.

# Acceptance Criteria

- A lane aborts its own refused create: the recorded owner (or its descendant) runs recover with `--abort-create` and its own `--owner-pid`, and the provisional slot is removed.
- A different live process naming the owner's pid, but not descended from it, is refused.
- A process naming a different live ancestor is refused because it does not exactly match the journal owner; separately, a reused pid would have different start ticks and would not exactly match.
- `--abort-import`, a create resume, and removal still refuse an owner-only proof and still require the coordinator actor.
- The coordinator-ancestry path aborts a refused create exactly as before, including when the owner process is dead.
- An old pinned reader still reads journals written by the fixed code (no new persisted shape), shown by an old-reader probe over a journal the new code wrote.

# Notes

Number allocated by the lead coordinator on 2026-11-30, from a consumer report through its coordinator the same day: a lane's refused create had to wait for the coordinator to run its abort. Related: the release and heartbeat commands, which already accept the recorded owner process (or its descendant) as their actor proof.

## Resolution

Implemented in cfd38205e, review fold-ins in ab7713d09 and ad6732d65, landed on main as the four-commit replay ending c2d0a43a after gate-ad6732d65 GREEN (79 selected steps; nothing failed, incomplete, or known-red). `recover --abort-create --slot SLOT --owner-pid PID` without a coordinator requires the named process to equal the create journal owner by pid plus start time (start ticks), and the caller to be that process or its descendant, the same ancestry proof as release and heartbeat. `--owner-pid` is refused on every other recover route. Rust confirmed not to execute abort-create: recover_main ends create recovery with the Python-edition message, so there was no Rust behavior to mirror.

Limitations recorded honestly: no native test runs the abort from a descendant process of the owner; coverage instead invokes it as the owner itself and separately refuses a different live ancestor. The reused-pid/generation case is established by exact identity comparison rather than by manufacturing a recycled pid.
