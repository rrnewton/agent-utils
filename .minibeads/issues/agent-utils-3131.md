---
title: 'message-pacing: tiers, cooldowns, and spam telemetry for agent queues'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-16T18:40:00Z
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Implement `ai_docs/plans/2026-12-16-message-pacing.md`, starting
with tiered queue records, recipient spacing, sender cooldown, and
body-free telemetry. Owner directives never wait for pacing.

# Notes

## Residue (2026-12-17 reconciliation)

Tiers 0-3, spacing, deadlines, and body-free telemetry shipped
(`a0046da535`, `15daae0db9`), and owner directives never wait for pacing.
What remains is mostly the plan's own list: a coalescing digest for the
ordinary tiers, delivery alerts and tier 1/2 budgets, the spacing and
cooldown configuration knobs (the tier0 switch and deadline bounds exist;
the five named knobs don't), reserved bridge-shaped ids so owner provenance
isn't a spoofable shape check, delivery-time accounting, and Python pacing
beyond library judgement. Two items aren't in that list and matter more.
The owner 262 verification — reference model, seeded fuzz, crash injection
at every persistence boundary — hasn't been built, and "The watcher never
answers prompts itself." is still in the live notice
(`rs/agentctl/src/agent_watch.rs:4773`) and the user guide, because the
owner254 prose hold and the direct request to remove it were never
reconciled.
