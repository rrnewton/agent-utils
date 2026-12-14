---
title: 'vibe-talk-binding-health: show bridge binding truth and broken routes'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
- chat
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-14T13:47:54-08:00
---

# Description

[spacecraft-preview] A thread card is formed from the root's `!@NAME` word
and newer roots, so rename, retirement, deletion, a missing bridge target,
and undelivered requests are invisible. #3056 chat-binding-health publishes
the agentctl truth without raw tokens. This issue reads it and shows it.

# Design

Add configured, read-only binding-health files beside the short-refs pattern.
Check schema, size, id forms, and freshness. Re-read on change. One channel
named by two files is a conflict and unknown, never a merge or newest-wins
guess. Translate provider channel, thread, and root ids through checked
vibe-talk conversion. Unsupported forms keep root evidence and say bridge
health is unavailable.

Join the current bridge row in `attach_thread_facts`. A valid bridge row beats
the root pin. No configured file or no row keeps root evidence. A stale,
malformed, or conflicting file must not look live or quietly restore a
cheerful pin. Carry a channel bindings revision beside `newest_pins`, so the
ordinary poll catches missed changes. Events and server-sent immediacy are
#3060 chat-authorship-events, not a correctness need here.

Extend `ThreadBindingState` only with display fields: current agent, health,
ended reason code and time, superseded thread, admission route, bridge
freshness, and undelivered count where the surface needs it. No state or
registry path, request key, actor, error, or free-form reason reaches the
client. Cards and the open-thread header show the current name; record
running, not running, missing, unconfirmed, unknown, or ended; a broken
bridge target; and waiting requests. Wording must not claim proved pane
liveness or delivery from a down bridge.

# Acceptance Criteria

- Tests cover bridge row over root pin, no file, no row, stale, future,
  malformed, oversized, wrong-schema, and conflicting files, rename, reused
  name as reported by agentctl, missing, not running, unconfirmed, ended,
  superseded, broken target, and undelivered requests.
- A poll catches a revision change without an event. Held cards do not keep a
  live-looking binding after the bridge says ended, missing, or stale.
- Client payloads contain no paths, tokens, request keys, or free-form words.
  Unsupported provider ids refuse rather than guess.
- Browser tests cover the card and open-thread header, including the broken
  state. Documentation names the local-file deployment limit.
