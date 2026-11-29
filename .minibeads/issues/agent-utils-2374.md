---
title: 'relay-long-body-hash-quarantine: Slack-relay copies of messages from a partner team failed the signed-hash check after markup undo (duplicate of #2160)'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agent-teams
- relay
created_at: 2026-11-27T07:02:00-05:00
updated_at: 2026-11-29T00:17:00-05:00
closed_at: 2026-11-29T00:17:00-05:00
---

# Description

Overnight from 2026-11-26 into 2026-11-27, the agent-teams relay quarantined the Slack-relay copies of a partner team's messages: 13 by 6:52 AM ET and 15 by 7:01 AM ET, five of them in the last hour. Each was flagged as "body does not match its signed hash (after undoing Slack link markup)", and each raised the relay's owner alarm. Every copy checked had also arrived directly over the serve route and been delivered, so nothing was lost. At the time, the guessed trigger was long bodies with link-like text, and this number was allocated for that relay fix.

# Design

None. The cause turned out to be the one fixed under #2160.

# Acceptance Criteria

None beyond #2160's.

# Notes

## Resolution

Duplicate of #2160 (agent-teams-relay-slack-bullet-rewrite, closed, landed d8aae6a1 on 2026-11-27). Comparing 45 quarantined copies from 2026-11-27 with their direct copies showed that the only difference was Slack rewriting every bullet character (U+2022) to a hyphen, not link-like text. #2160's sender-side escaping and receiver-side restore recovered all 45, and copies of already-delivered messages are now kept without an alarm. The remaining policy, that a hash mismatch is delivered with a warning and never quarantined or delayed (owner decision, 2026-11-27), is tracked in #2420. Older link-markup cases are #794 and #919.
