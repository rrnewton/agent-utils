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
updated_at: 2026-12-14T13:47:54-08:00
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
