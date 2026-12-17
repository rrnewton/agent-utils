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
updated_at: 2026-12-17T20:30:00+00:00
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

## Slice zero, D1, and D2, 2026-12-15

[spacecraft-preview] The defaults are accepted, and slice zero is the
words below. Authorship is proof, not routing. Filed words that change:

1. `unknown` is a fifth kind. The four filed kinds cannot say an
   unproved caller, a legacy record, or a lost stamp.
2. A command reply does not name its routed target. It names a proved
   caller, who may differ from the target, else unknown.
3. No CLI write queues a wake-up. The running publisher does, once per
   changed revision. Dedupe is that compare plus the consumer.
4. `binding.changed` means the health document changed. Time, registry,
   and request facts can change it, not only a binding.
5. A bad author block refuses the stamp, not the message. A future
   origin must not stop live posts from an older consumer.
6. No request gains a binding tuple. A binding id rides only on a notice
   whose exact row is in hand. Capture and trace carry no generation in
   this issue, because no one snapshot proves it.
7. Python gains no producer, sink, mirror, or parity fixture. A standing
   notice file a Python rename queued is unknown. A lost or corrupt file,
   or a crash before queueing, regenerates in Rust from the row's pending
   source as a binding notice with that row's id, because Rust, Python,
   and legacy sources prove the notice and row, not the writer.
8. Only the wake consumer and display wait for #3057
   `vibe-talk-binding-health`. Proof, wire, wake producer, and stamp
   store need no binding truth, and the wake stays off by config.

Delivered in this commit, agentctl 0.18.0, with no vibe-talk code. D1
is proof and wire. A typed context with no default threads through the
transport, the bind-guard caller gains its generation marker, and reply
and notice blocks store the stamp with the words. Every production
caller says a closed kind and origin, or unknown. `message.posted`
always sends `author`, `binding_id`, `reply_ordinal`, and
`replied_to_message_id`, additive in `agentctl.chat-event.v1`. D2 is the
wake producer. `binding.changed` is a sink kind a sink names to opt in,
the queue proof branches on it, and the running publisher queues it
once per changed revision it wrote. The chat guide, the
quickstart, the shared rename guide, the harness matrix, and the
changelog state the taxonomy, the latency sum, and the upgrade order.
Latency is the 10 second check plus a round that may block, the worker
poll, and one post. That sum is never a promise. A down or stuck bridge
wakes nobody, and poll stays the truth.

What remains keeps this issue open. V1 is checked ingest and the stamp
store, with no display. It needs no binding truth. #3057
`vibe-talk-binding-health` has not landed, so V2 and V3 wait for it. V2
is the wake consumer: reread, fold, dirty flag, poll unchanged. V3 is
display: an open-thread chip and a server mismatch, with no cards,
timelines, or dividers. No slice combines agentctl and vibe-talk code.
So this commit claims no consumer cache, stamp store, wake reread, or
display. The wake stays off until a sink names it, which should wait
for a consumer that knows it.

One seam breaks a default and is not filled by drift. The bridge-tag
replay rule backfills a typed origin into a legacy fixed-text reply before
its send. A failed first send, judged unknown, therefore retries as a
typed bridge notice. The approved durable fields cannot tell that backfill
from a typed origin, and an author block is never backfilled. The guide
states the limit. A coordinator decision is needed if that retry must stay
unknown.

Unverified: no cargo, build, test, gate, live bridge, registry, sink,
or page was run or read for this slice. The proved-caller rate for real
agent shells stays unmeasured. Tests were written but not run, and the
full acceptance matrix is not covered in this slice.

## Cold review fixes, 2026-12-15

[spacecraft-preview] The slice above is not D1 and D2 done, and no
vibe-talk acceptance is claimed. Stamps take the shared
`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` grammar. Caller proof is the checked
path over every record, ancestry before the cloud word, no relay proof
for chat, and errors unknown and restricted; nothing verifies the
resolved registry is the bridge's, in help, guide, and matrix alike.
Publisher, worker, and startup transport share one sink config, the
wake label comes from the written document, and cap trims batch under
one count rewrite where the count lock can be taken. A wake never waits
for that lock, so a busy lock alone defers trimming; any other lock
error still drops the excess oldest, logged uncounted, so the cap holds
for posts and wakes and the count can understate a gap. No wall-time
loop bound is claimed. A publish first caller stands only for a
standing ledger entry. Rule 7 above states the Python regeneration.
The legacy fixed-text backfill seam is explicitly accepted for this
issue, not called proof, as the guide states. Lenient author decode
starts after the 64 KiB file bound and strict parse. The generation
marker is a local CAS-equivalent, form checking is not proof, wakes are
idempotent hints, and an extreme wake can exceed a consumer limit.
Breaking Rust API is named in the 0.18.0 changelog.

Observed-sink tests now cover publish and threaded publish, relay
receipt, rebind and replaced rows, trace driver root and collector
parts, and caller-proof gathering, plus config edit without restart,
the busy lock, a link or pipe count lock trimming a post
and a wake to the cap uncounted, boundary names, and the durable bound.
Still owed for the filed matrix: sweep and already-bound ids; goal,
goal-failure, and retire notices; bang who, refusal, and collision; trace retry,
stand-alone omission creation, and wire parts (a later part's derived
id is not a UUID today); capture across rename or repoint; edits and
deletes emitting no event; no-token and request-key negatives on the
whole record; multi-sink subsets; a multi-channel document; CLI and
Python writes queueing no wake; a wake flood dropping a post; and
per-harness fixtures. Unrun: no cargo or gate ran.

## Residue (2026-12-17 reconciliation)

Agentctl's half stands: `81a16a7927`, `831f52469a` and `c65f893b2a`
(0.18.0–0.18.2) stamp every bridge post with a closed kind and origin or
`unknown`, carry the exact binding row where one is in hand, and queue one
opt-in `binding.changed` wake per changed binding-health revision the
running publisher wrote. Nothing consumes any of it. Vibe-talk's sink
ingest still requires a message id and reads only the provider sender, so
V1 checked ingest and the stamp store, V2 the wake consumer, and V3 the
open-thread display are all unbuilt, with V2 and V3 waiting on #3057. The
acceptance matrix the cold review listed is also still owed, along with a
run of the authorship tests and a measured proved-caller rate. The legacy
fixed-text backfill seam is accepted for this issue and stated in the
guide, so it isn't part of the residue.
