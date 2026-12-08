---
title: 'thread-naming-agent-backend: thread naming on the ElevenLabs agent summarizer backend'
status: closed
priority: 2
issue_type: feature
external_ref: gh-358
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #358 (a bot account, open). On the ElevenLabs agent backend, vibe-talk serves summaries, digests and the Discuss side agent, but thread naming is not offered. The README status table also still claims the ElevenLabs summary path was never run live, which is stale.

Triage 2026-12-08: closed, folded into #2152 vibe-talk-summarizer-backend-interface. The details to carry into #2152 are the stale README status line and the Discuss detail below, so neither is lost in the fold.

# Design

Implement thread naming through the configured ElevenLabs agent over the same text path the other summary kinds use, or document concretely why it cannot be done. Correct the stale README status line either way.

Fold detail for #2152: thread naming must be offered or refused by name on the agent backend, the README must stop claiming the ElevenLabs summary path was never run live, and the Discuss state must be reconciled: this report says the Discuss side agent is served on the agent backend, while #2152 describes Discuss as not answered there, so #2152 should establish which is current before designing the interface.

# Acceptance Criteria

- Thread naming works on the ElevenLabs backend, or the limitation is documented with its reason.
- README status matches live behaviour.
- Tests cover naming on the agent backend and the no-backend case.

The criteria above are the original ones, to be met under #2152; this issue is closed because it is folded there, per the resolution in Notes.

# Notes

GitHub #358 (a bot account, 2026-11-23). Related: #1325 discuss-on-agent-backend and #2152.

Resolution, triage 2026-12-08: closed as folded into #2152 vibe-talk-summarizer-backend-interface, including the stale README line and the Discuss reconciliation detail in the body above. Do not implement this separately from #2152.
