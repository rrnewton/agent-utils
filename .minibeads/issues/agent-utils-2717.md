---
title: 'chat-reply-metadata-success-log: the bridge logs reply-to metadata only on a downgrade, so a linked reply cannot be confirmed from its log'
status: closed
priority: 2
issue_type: feature
assignee: mu-receipt
labels:
- agentctl
- chat
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-14T22:00:00+00:00
closed_at: 2026-12-14T22:00:00+00:00
---

# Description

The chat bridge logs a reply's reply-to metadata only when it downgrades it. An operator therefore cannot confirm from `bridge.log` that a reply was linked to its thread message.

# Design

- Log one positive line per reply, saying whether reply-to was set or none.
- Carry no ids beyond the message id.

# Acceptance Criteria

- Each reply sent produces exactly one such line, with reply-to set or none, shown by a test through the bridge's outbound stub.
- The line carries no ids other than the message id.
- The existing downgrade lines are unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-receipt, after #2615 lands, as its own commit. A follow-up to #2629.

## Close note

One eprintln bridge line per successful reply, provider message id only, set/none; stub test both; downgrade unchanged.
