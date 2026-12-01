---
title: 'shepherd-vibe-talk-identity-alert: alert the liaison at once when vibe-talk runs as the wrong account'
status: open
priority: 2
issue_type: feature
assignee: mu-probebackoff
created_at: 2026-12-01T08:45:00-05:00
updated_at: 2026-12-01T08:45:00-05:00
---

# Description

[watermelon-full-preview] On 2026-12-01 vibe-talk ran as a bot account instead of the configured owner for about 4 h after the reboots (it identified as a bot account where the owner account was expected; the cache even warned it held messages read as another account). Nothing told a human: the app's own probe crash loop of #2657 vibe-talk-startup-probe-crashloop-burns-owner-quota was the loudest symptom, and it was found by quota damage, not by an alert. The post-boot shepherd/restore check should compare vibe-talk's identified account against the configured owner and alert the liaison at once on a mismatch.

# Design

Deterministic, no LLM in the path, coordinated with mu-bootrecovery so the check lands inside the #2667 boot-recovery-agent-and-receipt receipt flow (and its #2669 boot-receipt-message-per-revived-lead messages) rather than beside it. After a boot, once vibe-talk has started, the check reads the identified-account evidence (the app log's identified-account line, read-only) and the configured owner, and on a positive mismatch queues one alert to the liaison via agentctl send --queue-only naming the identified account, the configured owner, and the boot. A match, a not-yet-identified account, or vibe-talk not running each produce no alert (the receipt still records the observed state); only a positive mismatch pages. The send is queue-only so it needs no user certificate and survives the pre-cert window that stalled the 2026-12-01 judge.

# Acceptance Criteria

- A post-boot run where vibe-talk identified as an account other than the configured owner queues exactly one liaison alert naming both accounts and the boot, before any LLM judge runs and with the user certificate absent.
- A matching identity, a missing identified-account line, or vibe-talk down queues no alert, and the receipt records which of those was observed.
- The check performs no writes to vibe-talk, its shim, or any live service (read-only log/config evidence only) and makes no requests to the live server's ports.
- The hook lives in the #2667 receipt flow owned by mu-bootrecovery, agreed with that lane before it is written.

# Notes

Fast-track liaison 1408, 2026-12-01, companion to #2657. The in-app half (refuse to POST on a positive identity mismatch, reads continue) is in #2657; this issue is the human alert when it happens at boot.
