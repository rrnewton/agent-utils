---
title: 'abort-create-owner-proof: let the lane that owns a refused create abort it, with the journal owner as the proof, scoped to --abort-create only'
status: open
priority: 2
issue_type: bug
assignee: mu-wshooks
labels:
- wrkslots
created_at: 2026-11-30T17:05:00-05:00
updated_at: 2026-11-30T17:05:00-05:00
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
- A reused pid (same pid, different start ticks) named as `--owner-pid` is refused.
- `--abort-import`, a create resume, and removal still refuse an owner-only proof and still require the coordinator actor.
- The coordinator-ancestry path aborts a refused create exactly as before, including when the owner process is dead.
- An old pinned reader still reads journals written by the fixed code (no new persisted shape), shown by an old-reader probe over a journal the new code wrote.

# Notes

Number allocated by the lead coordinator on 2026-11-30, from a consumer report through its coordinator the same day: a lane's refused create had to wait for the coordinator to run its abort. Related: the release and heartbeat commands, which already accept the recorded owner process (or its descendant) as their actor proof.
