---
title: 'message-pacing: tiers, cooldowns, and spam telemetry for agent queues'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-16T18:40:00Z
updated_at: 2026-12-16T18:40:00Z
---

# Description

Implement `ai_docs/plans/2026-12-16-message-pacing.md`, starting
with tiered queue records, recipient spacing, sender cooldown, and
body-free telemetry. Owner directives never wait for pacing.
