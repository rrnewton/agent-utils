---
title: 'thread-replies-helper-action: an optional outbound helper action that reads a thread, so a bridge can verify whether it answered there'
status: open
priority: 3
issue_type: feature
assignee: unassigned
labels:
- agentctl
- chat
created_at: 2026-11-29T11:00:00-05:00
updated_at: 2026-11-29T11:00:00-05:00
---

# Description

A bridge's own records cannot prove whether a request was answered outside reply capture: a reply typed inline in the provider thread, or sent before reply capture existed, leaves the request's reply_count at 0 forever. #2555 closure-no-reply-false-warning therefore makes the closure notice claim nothing it cannot verify locally (a publish recorded in the bridge's publish ledger, or a captured reply). The remaining gap is a provider read: the outbound helper protocol (send, update, delete, reactions, resolve_sender, list_members) has no action that reads a thread.

# Design

- Add an optional outbound helper action `thread_replies` to the command-transport protocol: request {version, id, action: "thread_replies", channel_id, thread_id, after} and a bounded response listing the thread's messages from the bridge's own posting identity after `after` (message ids and times are enough; bodies are not needed).
- The bridge treats the action as optional capability: a helper that refuses it, answers with an unknown-action error, or times out means "unknown", never "no reply". Every caller keeps the #2555 rule that unknown is never claimed as unanswered.
- The provider helper that real bridges run lives outside this repository; it must add the same action before any live bridge can answer it. This issue covers the agent-utils side (protocol, transport method with a default unsupported refusal, and the closure-notice caller from #2555 using it when available) plus the protocol documentation the helper implements against.

# Acceptance Criteria

- The outbound protocol documents `thread_replies` (request, bounded response, error shapes) beside the existing actions.
- A transport whose helper does not implement the action returns a named unsupported outcome, and the closure flow treats it as unknown.
- Test: with a fake helper implementing `thread_replies`, a closed request whose thread the bridge answered in is dropped from the unanswered listing; with a helper that lacks the action, the same request stays unknown and is never claimed unanswered.

# Notes

Split from #2555 on 2026-11-29 by the lead coordinator's decision: the local-evidence slice of #2555 ships first because it already makes every false "got no reply" claim impossible. Related: #2338 (reply windows), #2456 (closure notice ids).
