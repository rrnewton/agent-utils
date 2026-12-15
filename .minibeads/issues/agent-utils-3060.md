---
title: 'chat-authorship-events: name bridge post authors and wake on binding change'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
- vibe-talk
- chat
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-15T02:23:03-08:00
---

# Description

[spacecraft-preview] Ordinary bridge posts carry one shared provider account.
An optional text header is not proof of which agent wrote a post. #3056
chat-binding-health and #3057 vibe-talk-binding-health make current binding
truth correct by poll. This issue adds sooner wake-ups and checked authorship.
It must not make either one depend on a droppable event.

# Design

Thread author context through the bridge transport choke point. Extend
`message.posted` with `author` holding kind (`agent`, `bridge`, `operator`,
or `trace`), agent name and generation marker where proved, and a closed
origin code. Add binding id, reply ordinal, and replied-to message id only
where the call site proves them. Do not publish a raw token or a request key
a reader does not need. A root carrying owner words but posted by the bridge,
a bridge notice, a captured reply, a command reply, a publish, and a trace
post must each have one stated kind and origin.

Add `binding.changed` as a wake-up only: event id, time, bridge label,
channel ids, and the new #3056 chat-binding-health revision. It carries no
second copy of binding rows. CLI writes by unbind, rename, open-thread, and
#3058 chat-rebind-thread may queue it, but a down bridge may not deliver it.
Consumers always reread the snapshot and poll its revision.

Vibe-talk checks sink records as a trust boundary. Channel authority,
provider id forms, bounds, closed codes, and duplicate event ids are proved
before use. If authorship is shown after a provider reread, persist the stamp
under the checked message identity and state cache merge and retention rules.
A dropped or late event leaves authorship unknown, never guessed from text.
The open thread may mark a proved author who is not the bound agent. Timeline
dividers are out of scope until bounded binding-change history exists.

# Acceptance Criteria

- Every bridge post path has a test for kind and origin, including notices,
  owner-word roots, captured and command replies, publishes, traces, retries,
  and a call site with no proved agent.
- Binding writes queue one deduped revision wake-up where sinks are configured.
  A dropped, delayed, duplicated, or out-of-order event cannot change truth.
- Vibe-talk refuses wrong-channel, malformed, oversized, and open-ended author
  fields. A provider reread neither loses a proved stamp nor lets text forge
  one. Unknown authorship displays as unknown.
- Sink and client payloads have no raw token or unneeded request key. Sink
  drop and age bounds stay in force.

# Notes

## Evidence, 2026-12-14

[spacecraft-preview] Code inspection at #3056 `ecbfe0a7f`. Full audit:
`ai_docs/reports/research/2026-12-14-chat-bridge-alert-authorship-audit.md`.

The sink choke point exists, but submissions carry no author. Reply origin
does not distinguish captured and command replies. Bridge-target requests can
hold no agent token, and current configuration is not proof after a repoint.
Origin codes, unknown, generic publish, trace, stale-composer text, edits,
and fresh-id retries are unsettled. Sinks must opt into kinds, queues do not
dedupe, and vibe-talk refuses a message-free wake-up today.

Decide taxonomy, durable proof, wire, retry and edit rules, sink choice,
trust, and the stamp store first. Python is none: no Python producer, sink,
schema mirror, or parity fixture, but a Python or older writer's loss of new
durable author facts must be stated as unknown, never guessed. The audit's
acceptance matrix gives one fixture per layer. Start after #3057
`vibe-talk-binding-health`; the rebind case also needs #3058
`chat-rebind-thread`.

## Current audit, 2026-12-15

[spacecraft-preview] Audit only, on local `origin/main` `ae4ca19c8`.
Full audit:
`ai_docs/reports/research/2026-12-15-chat-authorship-events-audit.md`.
No code, version, guide, or matrix change stands in this slice.

#3056 `chat-binding-health`, #3058 `chat-rebind-thread`, and #3059
`chat-bridge-down-alert` have landed. #3057
`vibe-talk-binding-health` has not. No light author or event slice is
decision-free. A transport field, bridge-only stamp, durable
captured-or-command field, publisher wake-up, CLI wake-up, unknown-kind
ignore, or queue dedupe each freezes a choice by drift.

The hard facts are plain. A command reply proves a routed request,
not a caller, because its key and reply id are not secrets. A captured
reply needs a stamp at capture time, before a repoint. Bang and pending
notices hold no origin. Generic publish serves the CLI, trace, and the
watcher alarm with no author. The publisher revision changes for time
and registry facts, not only binding writes. Additive author keys can
ride through an older queue reader, but a new kind cannot. Python has
no producer or sink, but Python rename writes pending notices.

Freeze proof or attribution, taxonomy, durable facts, binding facts,
wire, retry and edit, wake source, sink opt-in, trust, stamp store, and
older-writer loss first. The audit gives recommendations, not approval,
and a slice order after #3057 `vibe-talk-binding-health`. No cargo,
build, test, gate, live bridge, or live registry was run or read.
