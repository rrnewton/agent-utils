---
title: 'chat-bridge-down-alert: a dead target cannot hold owner work silently'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- chat
- watch
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[spacecraft-preview] Owner requests sat untyped for days while a bridge
target was unregistered and health was down. `chat health` can say DOWN, a
running bridge has an undelivered alarm, and `chat stranded` can list old
work. Yet no proved path reached a person or a live coordinator in that case.

# Design

First reproduce which layer failed, without reading a live private registry:
bridge stopped or running, alarm off or acknowledged, no outbound helper,
watcher scope, notice routed to the dead target, or delivery state outside
the watcher's queue check. Record the evidence in this issue before choosing
the smallest fix. Do not add a second alarm system if an existing route only
needs scope or routing repair.

The standing contract is that a watcher outside the failed bridge checks
bridges discovered for its registry. A running bridge whose target is missing,
or a bridge with owner work undelivered past the existing alarm bound, raises
one deduped episode with bridge name, channel count, target state, waiting
count, oldest age, and the exact health and repair commands. It carries no
message text or request key. Backoff, acknowledgement, reason change, and
recovery follow existing owner-alarm rules where they fit.

Intentionally stopped bridges with no waiting work stay quiet. Unreadable or
partial state is could-not-check, never healthy and never missing proof. The
notice never goes only to the dead target. If the coordinator and configured
alarm bridge are the broken route, the watcher health output still fails
visibly and names that no route remains.

# Acceptance Criteria

- A fixture for the proved failure layer fails before the fix and alerts after
  it. Other layers above are tested or ruled out with evidence.
- Missing target, stale undelivered work, stopped quiet bridge, partial
  registry, unreadable bridge, ack, backoff, reason change, and recovery each
  have a test. One episode does not spam.
- Alert text has counts, age, state, and repair commands, but no message text,
  token, path beyond the operator command, or request key.
- Help and guides state which watcher must run, its scope, and the no-route
  limit. #3056 chat-binding-health and chat health agree on target state.

# Notes

## Evidence, 2026-12-14

[spacecraft-preview] Code inspection at #3056 `ecbfe0a7f`, with no live state
read. Full audit:
`ai_docs/reports/research/2026-12-14-chat-bridge-alert-authorship-audit.md`.

A bridge whose target is unregistered cannot start or open a new owner-loop
pass, so its alarm cannot run and new provider work is not admitted. The
headless loop has no undelivered alarm step. `watch-agents` checks registered
agent queues, not bridge state, and its route does not prove a candidate live
or fall through on send failure. `watch` repairs configured units and alerts
only a proved-alive coordinator. Binding health, chat health, the bridge
alarm, the queue check, and stranded use different target and age rules. A
live alias is one disagreement.

Cloud and unknown are separate cases. A cloud target takes the pane loop, has
record state only in binding health, and gets no watcher agent episode, though
its registered queue is seen. An unknown harness has no health branch, and
unknown health on a partial registry is neither missing nor recovery. One
watcher covers one registry, but unattributable index evidence reaches every
watcher. An undiscovered state, index off, a two-registry claim, either
discovery cap, and two watchers on one registry each need a rule.

No bridge-alert off switch or row schema stands. Queue zero, the bridge run
alarm, outbound off, index off, and `--check-only` are five different things.
The report is version one, persisted watcher state has no schema field, and an
older watcher can drop a new episode field. Cadence and budget are their own
decision: the interval starts after the pass, the budget bounds agent checking
only, and an unchecked bridge must advance and end nothing. Python is none. No
Python watcher, command, schema mirror, or parity fixture.

No read-only row is decision-free yet. Decide the watcher and registry scope,
missing-target predicate, bound and busy rule, reader, cadence and budget,
target kind, identity and row, schema version, configuration and kill switch,
route proof, episode and acknowledgement, and repair commands first. The audit
recommends `watch-agents`, then read-only rows, then episodes. Its acceptance
matrix gives one fixture per layer, from bridge start to Python none.

## Alias target prerequisite, 2026-12-14

[spacecraft-preview] Partial, and the issue stays open. This is the #3057
vibe-talk-binding-health producer slice the joint audit calls D0. It is not
alerting progress: no watcher row, episode, acknowledgement, or route.

A configured bridge target that is not a registered name now follows its live
rename alias read-only in binding health, at `as_of_millis` and under the
resolving walk's chain bound. The chain must keep one generation token and end
at a readable record whose current token that is. Health and lifecycle come
from that record. The configured name stands in `target.agent_name` and every
route, and v1 gains no current target name. A registered target is never
followed, readable or not. An expired or broken alias is not pruned. It keeps
`missing` on a complete registry and `unknown` on a partial or unavailable
one. A partial read that can read the end record still proves it.

Fixtures cover live running and not running, a chain and its bound, expiry at
the document time, a replaced token, a token change, a corrupt alias, an
absent end, a cycle, partial, unavailable, and no alias file removed by a
read. Cargo was unrun in this lane while a broad gate ran, so those fixtures
are authored, not yet proved here. Every decision above still stands before
a read-only row.

## Implemented notify-only, 2026-12-15

[spacecraft-preview] The approved decisions are coded in one commit,
untested in this lane (no cargo, build, or gate), so this stays open
for the coordinator gate. Three filed words change. A stopped bridge
with a missing target alerts even with no local work; "stopped and
quiet" covers only a target that still stands. Binding health and
the watcher agree on record target state; `chat health` may say DOWN
sooner because it probes panes. Scope damage no one watcher owns
fails the report but sends no notice.

`watch-agents` checks its registry's discovered bridges every full
pass: missing target, old bridge work, or attributable unreadable
state, no liveness probe for any kind, one episode per bridge to a
proved-live agent else the owner-alarm bridge else a failing report.
Settings and flag switches, opt-out, budget and rotation, ack
stamp, backoff, recovery, and `bridge_alerts` under v1 stand as
decided. Agentctl 0.16.0, assembled on the #3058
chat-rebind-thread landing and the amended alias prerequisite: the
registry read's target stays optional, and thread rebind passes
none and reads no alias.

Cold review then closed the route. A cloud notice carries no
withdrawable id and a recipient proved gone has no queue, so
neither refusal silences a reminder; only a copy in flight or a
queue state a pass cannot judge holds one back, and a queue copy is
withdrawn under the exact id it was sent with, a requeue's
included. Recipient proof is per kind, so a stopped headless
wrapper or an unrecognised word is never the route. A reason change
never reuses the id before it, an entry name rides escaped, and a
gone bridge keeps its id under a symlinked spelling. Fixtures add
those shapes, production discovery and facts to a notice, and
`chat alarm ack --bridge-down` through the binary, all unrun in
this lane.

Limits: the four-full-bridge budget measurement was not
run, so 20 seconds rests on the #3056 chat-binding-health fixture;
acceptance fixtures are core, reader, discovery, production-facts,
and CLI fixtures, not
one live-shape fixture per audit layer; two watchers on one registry
stay an operator limit. Python none.

## Residue (2026-12-17 reconciliation)

The alerting landed in `5b6b1969f2` (agentctl 0.16.0) on the alias
prerequisite `6881481ca5`: every full `watch-agents` pass checks its own
registry's discovered bridges, one episode per bridge goes to a
proved-live agent else the owner-alarm bridge else a visibly failing
`bridge_alerts` envelope, and `chat alarm ack --bridge-down` stamps
acknowledgement. What keeps this open is evidence, not behaviour. The
four-full-bridge budget measurement still hasn't run, so 20 seconds rests
on #3056's fixture, and nobody has recorded the incident fixture failing
before the fix or closed the audit's per-layer matrix in live shape. Two
watchers on one registry also stay an operator limit. Measure the budget,
record those fixtures, and this closes.
