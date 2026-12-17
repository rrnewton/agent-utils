---
title: 'agentctl-pi-headless: Pi RPC through the headless wrapper'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-16T20:00:00Z
updated_at: 2026-12-17T05:00:00Z
---

# Description

Pi RPC carries state, prompt, steering, abort, compaction and settled
events, so the headless adapter maps onto it directly. Approvals never
wait: Pi asks nothing before tool calls, extension dialogs are cancelled
at once because a dialog blocks the prompt behind it, and the default
unit runs without `--no-approvals`.

Fake-RPC fixtures cover the lifecycle, and live probes with no model call
covered `get_state`, dialog cancellation, a handled extension command,
`abort` and thinking levels. A disposable wrapper with a real model turn
still owes proof, so this stays open for that run.
