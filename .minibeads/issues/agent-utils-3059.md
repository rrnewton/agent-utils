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
updated_at: 2026-12-14T16:51:48-08:00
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
