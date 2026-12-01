---
title: 'headless-send-chat-prefix-owner-claim: any CLI caller can claim owner standing with a chat- message id'
status: open
priority: 2
issue_type: bug
assignee: mu-headlessq
created_at: 2026-12-01T16:44:09-05:00
updated_at: 2026-12-01T16:44:09-05:00
---

# Description

Owner standing for a queued headless item is decided from its message id and text: an id that parses as a chat request key (`chat-<key>` shape) counts as an owner prompt, and owner items go first at boundaries and through the fairness yield. Message-id validation accepts that shape from any caller, and the CLI headless send path accepts a caller-chosen `--message-id`. So any lane can run `agentctl send NAME --message-id chat-<64 hex>` and have its normal send treated as an owner item, jumping the queue fairness that keeps owner traffic ahead of agent traffic. This predates the starvation fix; that work made owner standing load-bearing in more places (the fairness yield, owner-first mid-turn order, the special-head hold exemption), so the claim now buys more than it did.

# Design

Refuse the chat-request id shape at the send boundary for ordinary callers: in the headless send/enqueue paths (`send_headless`, `send_headless_with_receipt`, and the shared enqueue they use), reject a caller-supplied message id that parses as a chat request key unless the call is the chat bridge's own record path (`send_headless_for_chat`, which supplies the id itself from the admitted request). Keep the bridge path unchanged. The refusal names the reason (the id shape is reserved for chat requests) so a caller retrying with a generated id succeeds. Consider the same refusal for the interactive queue path if it shares the owner-standing rule.

# Acceptance Criteria

- `agentctl send` to a headless agent with a caller-chosen chat-shaped `--message-id` is refused before anything is queued, with the reason named.
- The chat bridge's own headless sends keep working (its receipt and mid-turn tests stay green).
- A test covers the refusal and the bridge path side by side.
- No queue entries are created by a refused send.

# Notes

Found during the cold review of the headless starvation fix; split out so that work could land without widening its scope.

Related note: the same standing can be claimed in miniature with a caller-chosen `turnover-` message id or a forged `agentctl-turnover` sender header (earns at most going alone plus one turn of hold, like any slash command today); fold that shape into the same refusal if it is cheap.
