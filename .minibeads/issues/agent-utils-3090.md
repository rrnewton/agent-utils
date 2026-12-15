---
title: 'agentctl-harness-switch-in-place: switch a live lane between Muse and Claude without losing its name, pane, queue, or chat bindings'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-15T06:35:00-05:00
updated_at: 2026-12-15T06:35:00-05:00
---

# Description

A lane should change harness in place, keeping its name, Herdr pane and tab, queue, slot, edges, and chat channel and thread bindings. Restart already proves pane reuse, queue carry, slot transfer, and journals; profile refresh refuses another harness, and native conversations cannot move between harnesses.

Design: `ai_docs/plans/2026-12-15-agentctl-harness-switch-in-place.md`.

# Acceptance Criteria

- Muse to Claude and Claude to Muse apply in the same pane, fresh conversation with handoff, queue IDs unchanged, slot transferred.
- Chat channel and active thread bindings still route by name and former token; no binding rewrite.
- Exact-token, idle, background, pending-journal, target-profile, and interrupted-switch refusals leave a resumable journal or change nothing.
- Codex refuses by name until observed fresh-session capture exists; headless and cloud refuse.
- Python and Rust agree, harness matrix and guides update, disposable real smoke both directions.

# Notes

## Slice 2026-12-15

Rust plan only: `restart NAME --switch-profile PROFILE --dry-run --expected-token TOKEN`. No exit or write. Apply, Python, and smoke remain.

Apply 2026-12-15: journal fence in revive and plain restart, pending revive resume, same-pane proof required, former token forced, handoff notice. Fake apply passes. Real disposable Muse pane exited and Claude launched in the same pane and tab with the fresh session, then Claude's workspace-trust dialog left the revive journal retained; no team pane was touched, and I did not answer trust for the owner.

Trusted disposable proof: Muse to Claude completed rc 0 in the same name, pane, and tab, with a fresh session and the old token in `former_tokens`. The seeded thread binding still named the agent and its former token, and Claude received and answered the handoff notice. The disposable was stopped after.
