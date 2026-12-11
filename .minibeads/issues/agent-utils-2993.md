---
title: 'codex-fresh-restart: a supported record-preserving fresh-session restart for interactive Codex'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T22:00:00+00:00
updated_at: 2026-12-11T22:00:00+00:00
---

# Description

No supported agentctl command restarts an interactive Codex lane
into a fresh session while preserving its record. The need is
concrete: a session that has lost a capability (for example
internal spawns refused after a trace event log byte limit, see
#2991) keeps working, but only a fresh session may restore it.
Whether a fresh session clears that cap is **unproven** in this
repository and must be measured, not assumed.

Current shapes, read against the code:

- `restart` has no fresh option. It selects the recorded session
  and revives it.
- `revive --fresh` refuses Codex, because Codex has no
  caller-chosen fresh-session selector. `revive --archived --fresh`
  ignores fresh and resumes the old session.
- `turnover` is headless-only and `reset` is turn-runner-only.
- `start` without `--resume` is fresh, but the name must be free
  and the queue starts empty. `adopt` has no slot argument.
- `stop` is not a path: a clear slot is removed after archival,
  there is no keep-slot flag, and undelivered prompts are cancelled
  as stranded. A same-name start restores neither.
- `anchor --new-conversation` is the only record-preserving
  candidate, and it is unsupported for this use: a prior bind sets
  the old goal session, anchor does not clear it, and delivery
  refuses a different live session until a revive clears those
  fields. No send may occur in the window.

# Design

One explicit verb or flag, for example `restart NAME --fresh`,
that keeps name, token, slot, cwd, profile, queue and lineage:

1. Require idle, no in-flight prompt, no queued harness UI input,
   and record background work. A handoff may be queued as the new
   session's first input.
2. Exit the harness through the existing restart journal, then
   launch Codex with no resume selector. Learn the new native
   session from live pane evidence, not from session stores.
3. Clear goal-session and resume fields in the same locked
   publication that records the new session, so delivery never sees
   a mixed record. Lineage records a fresh generation.
4. Failure before publication leaves the old record revivable.
   Failure after a proved new session must not resume the old one
   silently.
5. Unsupported harnesses refuse by name. The harness matrix gains
   the row in the same commit.

# Acceptance Criteria

- A bind, fresh, revive and send test: an archived-owner bind
  (#2981), then a fresh restart, then a revive, then a delivered
  send, with slot, cwd, profile and pending queue preserved and
  the new session different from the old.
- Refusals tested: mid-turn, in-flight prompt, queued UI input,
  unsupported harness, and a new session that cannot be proved.
- A disposable live Codex lane proves the real launch and session
  learning, or the live limit is named.
- The trace-cap claim is measured on a capped lane (one internal
  spawn through the normal path after fresh) or stated unproven.
  No trace or rollout store is read, and no trace-budget setting
  is changed.
- Python edition mirrored or Rust-only by name, with matrix row.

# Notes

Filed 2026-12-11 from a code-cited operator-sequence audit. The
interim anchor sequence is documented there as unsupported; this
issue is the supported command that replaces it.
