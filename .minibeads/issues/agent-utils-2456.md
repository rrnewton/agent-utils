---
title: 'chat-closure-notice-unknown-ids: a reply-window closure notice names requests by <nonce>_<ordinal> reply IDs that the bridge does not know afterwards (16 of 58 in one notice)'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- chat
created_at: 2026-11-28T06:07:00-05:00
updated_at: 2026-11-29T00:20:00-05:00
---

# Description

The consumer's coordinator reported on 2026-11-28 (bridge on services build 4a26c00c) that its bridge's closure notice for 58 retired requests named 16 of them by IDs of the form `<nonce>_1` (a long random token, an underscore, then `1`), and that those 16 IDs are unknown to the bridge entirely: no chat command finds them. The report does not say how the other 42 were named (the same bridge's held requests use short numeric reply IDs, such as 298).

A reading of main's code (not verified against the consumer's state) fits this:

- The closure notice lists each closed request with `reply_id: current_reply_id(record, alias)` (`closed_request` in `rs/agentctl/src/chat_runtime/reply_windows.rs`).
- `current_reply_id` (`rs/agentctl/src/chat_runtime.rs`) returns the request's reply alias when it has one, and otherwise `<reply_nonce>_<next_reply_ordinal>`. A request that never got a reply has next ordinal 1, hence `_1`.
- After retirement the request record is gone, so nothing maps that nonce form back to a request, and there may be no alias to look up either.

So the notice tells the agent about closed requests in a form it can no longer use. For unanswered requests, which are the ones the agent most needs to follow up, this is the common case.

# Design

- Name every closed request in the notice by an identifier that stays resolvable after retirement: the reply alias when there is one, and otherwise the request key, together with the message number and first line the notice already carries.
- Keep a bounded closure record (see #2455) that resolves those identifiers after retirement, so `chat thread` / `chat sent` can say "retired on DATE" instead of "unknown".
- If a nonce-form ID must still appear, resolve it too while the closure record holds it.

# Acceptance Criteria

- Test: a reply-window sweep that closes an answered request with an alias and an unanswered one without an alias produces a notice in which every listed ID resolves, before and after retirement, through the chat commands (to the request, or to its retired record).
- Test: no ID in a closure notice is reported unknown by the same bridge right after the notice.
- The notice format change is sent to the consumer before landing, in case any of its tools parse it.

# Notes

Reported 2026-11-28 by the consumer's coordinator, relayed through the consumer's lead; acknowledged by the lead coordinator as part of #2454-#2456.

- The 16-of-58 split is from the report. Whether all 16 were unanswered requests (the `_1` reading suggests so) is not confirmed.
- Related: #2338 (reply windows, closure notices, `reply-window-closures.json`), #2455 (messages for retired requests), #2454 (chat history).
