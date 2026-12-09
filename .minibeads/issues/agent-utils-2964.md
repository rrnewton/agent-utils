---
title: 'vibe-talk-summariser-gateway-403: the summariser has been refused by the AI gateway since 2026-12-08T19:46Z (agentic identity enforcement), so thread names and summaries are degraded'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- summariser
created_at: 2026-12-09T02:00:00Z
updated_at: 2026-12-09T02:00:00Z
---

# Description

The deployed instance's log has carried `summarizer_health` errors since 2026-12-08T19:46Z, hours before the 12e205b8b8 deploy: "summaries blocked: the AI gateway requires an agent identity for this request", HTTP 403, rule `prod_user_devserver_storm`, calling product vibe-talk; the summariser then reports "summaries degraded" (kind `thread_name`, model chain `claude-haiku-4-5`, consecutive failures). Thread names and summaries therefore fall back to their degraded forms. The refusal is the gateway's identity policy, not a vibe-talk code path: the identity the summariser presents from this host is not one the gateway accepts for this calling product.

# Design

Read-only diagnosis first (no credential handling by agents; credentials stay owner-side):

- Record exactly which identity the summariser presents (configuration names and the gateway's own refusal wording, never token values) and which identity the gateway's rule requires.
- Determine whether the fix is an ACL/allowlist change (the gateway admitting this host's machine identity for the vibe-talk calling product), a configuration change (presenting an already-admitted identity), or an owner credential action, and write the exact owner action into this issue either way.
- While summaries are degraded, the degraded presentation stays honest (the existing loud failure); no silent retry storm against the gateway.

# Acceptance Criteria

- The issue records the diagnosed cause with the gateway's rule and the identities involved (names only, no secrets).
- The exact owner action is written down (the ACL/config change, who performs it, and how its effect is checked), or the diagnosis shows a code/config fix this repository owns.
- After the action, `summarizer_health` reports healthy and thread names generate again, checked in the log and on a live thread.
- No agent handles credential material at any step.

# Notes

Found in the 12e205b8b8 deploy verification (vt-030-deploy-de9921bf); the 19:46Z start predates that deploy, so the release neither caused nor masked it. Diagnosis task: diag-2964.
