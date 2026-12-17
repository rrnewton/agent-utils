---
title: 'chat-binding-health: publish one bridge binding truth without tokens'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
- chat
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[spacecraft-preview] Vibe-talk can see only a thread root's immutable
`!@NAME` word. Agentctl holds the durable binding, resolves its generation
token, knows the bridge target, and knows which requests are undelivered, but
it publishes no binding-centred contract a reader can use. A retired or
renamed agent, a missing bridge target, and requests waiting for days can
therefore still look like an ordinary bound thread.

`chat bindings NAME` stays the one-agent bind-guard listing. `chat health`
stays the service verdict. This issue adds one bridge read model for display
and repair tools. It does not change routing, tab order, or alert policy.

# Design

Add `agentctl chat binding-health --bridge-state DIR [--json]`, schema
`agentctl-chat-binding-health/v1`. The CLI computes the document fresh,
read-only, and contacts neither Herdr nor the provider. A running bridge
publishes the same document atomically as `binding-health.json` in its state
directory on a relevant change and at a bounded heartbeat, following the
`short-refs.json` precedent. Prove the heartbeat fits the real loop and a
large fixture before fixing its bound.

The document has `as_of_millis`, a `revision` hash that excludes that time,
channel ids, registry status (`ok`, `partial`, or `unavailable`), bridge
target health and lifecycle, pending and last repoint agents and time, and
undelivered, stalled, and uncertain request counts with the oldest
undelivered time. Request terms reuse chat health or status definitions.

Rows are one current row per channel and thread: active first, else latest
ended. Duplicate active rows or identity tuples are stable-coded anomalies.
Each row has a bridge-scoped `binding_id` hashed from channel, thread, root,
and opened time; channel, thread, and root ids; state; stored agent name;
the existing `sha256:<12 hex>` generation marker or null; opened and ended
times; a closed ended-reason code; superseded thread; notice pending;
resolution status, route of resolution, current name, and lifecycle; health;
the agent admission rules would route to from durable state; and that
thread's undelivered count and oldest time.

Token resolution stays in agentctl. A nonempty token resolves only by current
or former token. Missing needs a complete registry read; partial or
unavailable registry state is unknown. Empty-token rows are name-only and
unconfirmed. Lifecycle is record state, not proved pane liveness. Omit raw
tokens even with `--show-tokens`, paths, request keys, text, errors, actors,
and free-form ended reasons. Derive reason codes from stored reasons.

Persist advisory `ended_at_millis` and `superseded_by_thread_id` in the same
atomic write as an ending. Do not keep `replaced_by` after its notice, because
that field is notice-owed state. Legacy and older-writer rows without the new
fields stay valid, and no routing or guard may depend on them. An unreadable
bindings file fails the CLI and never replaces a good published snapshot with
a false empty one.

# Acceptance Criteria

- Fixtures cover current and former tokens, rename, reused name, empty token,
  every lifecycle, complete, partial, and unavailable registries, missing
  active and ended routes, latest ended row, duplicate active rows, legacy
  rows, broken target, pending repoint, and request counts.
- No raw token, free-form reason, path, request key, or message text appears
  in the CLI document or published file. Revision ignores heartbeat time and
  changes when a binding fact changes.
- Published and fresh CLI documents agree on one fixture, apart from time.
  A failed read does not publish empty state. Large registry and retained
  request fixtures meet stated time and size bounds.
- Help, chat guide, and changelog state that health is durable record state,
  not proved liveness, and that #2950 agentctl-tab-ordering-policy pinned is
  not a synonym for healthy. Any shared resolver proves tab order unchanged.

# Notes

## Resolution (2026-12-17 reconciliation)

Closed as landed. `e8bb5768a2` (agentctl 0.12.0) puts one read model
behind `chat binding-health [--json]` and the running bridge's
`binding-health.json`, schema `agentctl-chat-binding-health/v1`: token-only
resolution, missing only on a complete registry, name-only empty tokens,
one current row per channel and thread with stable anomaly codes, request
counts, and no raw token, path, key, text, actor or free-form reason even
with `--show-tokens`. Advisory `ended_at_millis` and
`superseded_by_thread_id` ride the same atomic write as an ending, and
nothing routes on them. `6881481ca5` made a live alias target read as its
record instead of missing. The large fixture was measured rather than
assumed, and the display half stays with #3057, which hasn't started.
