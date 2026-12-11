---
title: 'codex-trace-cap-status: surface a Codex internal-spawn trace-cap refusal in agentctl status, if a safe signal exists'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T21:30:00+00:00
updated_at: 2026-12-11T21:30:00+00:00
---

# Description

A Codex agent can refuse an internal subagent spawn with
`trace event log reached its byte limit` while the main seat keeps
working. Nothing in `agentctl status` shows that loss, so a rule that
depends on that lane's subagents can be written against a lane that
cannot spawn them.

Audit result at filing: **no supported durable signal exists under
the allowed constraints**, so no status field ships with this issue.

- Trace and rollout stores are out of bounds for this feature, and
  no trace-budget setting is changed. The default is no change.
- Herdr pane info carries kind and lifecycle only. The Codex
  app-server client in agentctl is goals only
  (`rs/agentctl/src/codex_goal.rs`). No internal-spawn ability crosses
  either interface.
- Status is record plus probe plus specific optional findings
  (`rs/agentctl/src/subagents.rs` status paths). There is no generic
  degraded field. `probe_error` and `agent_status` must not be reused:
  consumers read the first as not live, and the main agent still works.
- The only candidate is pane text. The repository has no captured
  screen showing how Codex renders this refusal. It may be a harness
  row, a collapsed tool cell, or not drawn at all. A bare substring
  match would fire on this issue, briefs, grep output and summaries
  quoting the phrase: the trust-prompt false-positive lesson.
- A footer warning count names no cause. Asking the agent to spawn
  would give status a side effect. Agent self-reporting depends on
  model compliance and is not automatic evidence.

# Design

Smallest safe detection, only after evidence exists:

1. Capture one redacted real `agentctl read` screen of the refusal,
   with rows above and below, composer and footer, plus a narrow
   wrapped pane. If no strict anchor exists, close this as no
   supported signal and record the absence in the harness matrix.
2. A column-zero harness row with the exact phrase would be a strong
   anchor. A tool cell would need its exact spawn header and result
   block. Reject prose bullets, user prompts, indented output, quoted
   rows and footer warning counts.
3. The Rust watcher latches only that anchored row, following the
   `blank_working` precedent: a registry side file status only reads.
   Store schema, agent token, harness process identity, native
   session when known, `observed_at`, and source `pane`. Status must
   not latch its own read, and the latch duty must be explicit.
4. Status emits one optional field, for example
   `codex_internal_spawn_refusal` with kind, `observed_at` and source.
   It says observed, never currently refused. Suppress it after token
   or process identity changes. Absence means not observed, never
   healthy. Python reads the latch; writing stays Rust-only.
5. No watcher notice in the first change.

Known gaps even then: the watcher pass interval, output passing the
200-row read window between passes, paused and cloud agents, and the
coordinator seat. A capped lane may therefore stay unobserved.

# Acceptance Criteria

- A real captured fixture proves a strict anchor, or this issue
  closes as no supported signal with the matrix recording that.
- Tests include the real fixture, prose quoting the phrase, a user
  brief, grep output, another pane read, collapsed output, wrapping,
  identity change, and no watcher.
- `agent_status` and `probe_error` are unchanged by the finding.
- The harness support matrix gains the partial row in the same commit
  as any implementation.
- No trace or rollout store is read, and no trace-budget setting is
  changed.

# Notes

Filed 2026-12-11 after a repo-only signal audit. No Codex session
files were inspected for this issue.
