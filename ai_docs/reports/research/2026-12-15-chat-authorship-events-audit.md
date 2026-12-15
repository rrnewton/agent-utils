# #3060 chat-authorship-events: current audit, no light code slice

Date: 2026-12-15. Code inspection only, on local `origin/main`
`ae4ca19c8`. No live registry, bridge, queue, or page was read. No
cargo, build, test, or gate was run. A fetch in this session was
refused by the proxy, so `ae4ca19c8` is the newest main this
checkout already held, not a fresh remote proof.

## Verdict

Audit only. No author or event code slice is decision-free yet.

The filed kinds are `agent`, `bridge`, `operator`, and `trace`.
The code cannot prove one of those kinds, plus a closed origin,
for every post today. Some paths prove a bridge notice. Some
prove only a routed request. Some prove no caller at all. A
field at the transport, a bridge-only stamp, or a wake-up first
would freeze the taxonomy, proof, wire, or sink choice by drift.

#3057 `vibe-talk-binding-health` also has not landed. There is
no binding-health reader, claim, list, or open-thread binding
truth in `vibe-talk/` for a wake-up to wake, or for a mismatch
marker to compare with. The earlier audit,
`ai_docs/reports/research/2026-12-14-chat-bridge-alert-authorship-audit.md`,
said to start after #3057 `vibe-talk-binding-health` and the
choices. That order still stands.

This note rechecks the seams on landed code. It names what
changed, every production post path, the binding writes, and
the choices a coordinator or owner must freeze. Recommendations
are marked as recommendations. None is an approved decision.

## What changed since the first audit

- #3056 `chat-binding-health` landed, with the live-alias target
  fix. A running bridge recomputes binding health at most every
  10 seconds of loop progress and writes on a revision change or
  a 30 second heartbeat, in
  `rs/agentctl/src/chat_runtime/binding_health.rs:31` and
  `rs/agentctl/src/chat_runtime/binding_health.rs:649`. The
  publisher is therefore a real revision-change seam. It was
  only a slice under review in the first audit.
- #3058 `chat-rebind-thread` landed. It adds a durable thread
  notice, replaced notices, a journaled binding flip, and
  request settlement that can stamp a new explicit target on
  moved or adopted work. Answered work stays with its old
  request. See `rs/agentctl/src/chat_runtime/rebind.rs:1165`
  and `rs/agentctl/src/chat_runtime/rebind.rs:1428`.
- #3059 `chat-bridge-down-alert` landed. Its owner-alarm route
  still posts through generic publish, with a fresh operation
  id. The alarm id is used only in an error word. See
  `rs/agentctl/src/agent_watch.rs:10705`. A watcher alarm is
  now a named post path, not a guess.
- #3047 `chat-event-sink-state-failures` hardened the queue.
  The delivery worker posts only proved bytes of a known kind
  that the sink takes. Unknown keys ride through, so an older
  running bridge can deliver a newer `message.posted` key. An
  unknown kind is damaged and stays queued until age or count
  drops it. See `rs/agentctl/src/chat_event_sink.rs:1124`.
  Additive author keys and a new kind therefore have different
  upgrade rules.
- #3057 `vibe-talk-binding-health` did not land. No code in
  `vibe-talk/src/`, `vibe-talk/web/src/`, or `vibe-talk/tests/`
  names binding health. This is the blocking consumer fact.

Python is still none for a producer, sink, schema mirror, or
parity fixture. It is not absent from shared state. Python
rename writes bindings, pending notices, and bang posts in
`py/agentctl/subagents.py:11651`. It keeps unknown row keys,
but it builds a pending notice and a bang post from key,
operation, channel, thread, and body only. A new author fact
there is either written by Python rename too, or a Python
rename notice reads unknown by a stated rule.

## Light slices that do not stand

| Slice | Why it decides too much |
|---|---|
| Optional transport author, unknown by default | Freezes the type and unknown rule; most callers stay unknown |
| Bridge-only author on stored notices | Freezes origin codes and v1 wire; no consumer may trust it yet |
| Captured or command field on a reply | Chooses durable proof and older-writer loss; no consumer |
| `binding.changed` from the publisher | Chooses kind, opt-in, dedupe, and revision meaning |
| `binding.changed` from CLI writes | Chooses which writes, locks, and failure rules |
| Ignore an unknown bridge kind in vibe-talk | Acknowledges loss instead of a counted sink drop |
| Queue dedupe by event id | Chooses retry, drop count, and same-revision rules |

The vibe-talk row needs care. Its tail module says a kind it
does not read is ignored. `chat_event` at
`vibe-talk/src/slack/tail.rs:359` still needs one channel and
one message before it looks at the kind, so a message-free
wake-up refuses. An unknown kind with a message becomes
`Other`, and `Other` is not marked as from a bridge. It can
therefore count as provider stream life. Fixing that safely
needs a bridge-marked ignored shape and a rule for malformed
unknown records. It also chooses silent acknowledgement over
the sink's counted refusal. That is consumer design, in the
vibe-talk lane, not a free daemons slice.

## The choke point and the record

Every production helper post goes through
`CommandOutboundTransport`. Threaded send, top-level fallback,
and root publish call `note_posted` at
`rs/agentctl/src/chat_runtime.rs:4872`. Publish in a thread
delegates to threaded send. An in-place update and a delete
emit no `message.posted`. Reactions have their own record and
need no author in this issue, unless a decision says so.

`ReplySubmission` at `rs/agentctl/src/chat_runtime.rs:4394`
holds channel, thread, body, operation id, and reply metadata.
`RootMessageSubmission` at
`rs/agentctl/src/chat_runtime.rs:4522` holds channel, body, and
operation id. Neither holds an author, binding, ordinal, or
replied-to id as a typed fact. Test code builds the same
submissions, so a required field also changes fixture
constructions. That cost is fine after a freeze. It is not light.

The sink record at `rs/agentctl/src/chat_event_sink.rs:394`
holds schema, event id, kind, time, bridge label, channel,
message, thread where present, text, and the configured
provider sender. The bridge label is the configured target name
when the sink loads, at `rs/agentctl/src/chat_runtime.rs:8543`.
A repoint or rename can change it. It is a label, not a bridge
identity and not author proof.

The event id is the kind and the operation id. A stored reply
retry under the same operation id can queue the same event id
again, when the helper returns a receipt it already held. A
plain-metadata retry and a top-level fallback use fresh
operation ids, saved on the reply. Generic publish takes a
caller operation id, and a same-id retry is answered from its
ledger before the transport. Watcher, approval, alarm, and
stale-composer posts use fresh ids. No queue dedupe stands.
Count and age drops stand, at
`rs/agentctl/src/chat_event_sink.rs:406`.

No raw generation token or request key rides in the record
today. The operation id can be caller chosen for generic
publish, so a caller could put a key-shaped word there. The
issue words are no raw token and no unneeded request key. A
freeze must say if the operation id stays as it is, or if a
new author record needs a hashed or fresh event id. Changing
it breaks sink dedupe by the current id.

## Production post paths

### Stored replies

`publish_one` at `rs/agentctl/src/chat_runtime.rs:17600` is the
one stored-reply send. It proves the reply ordinal and the
answered message id from durable records. It does not prove a
binding id. A request holds no binding tuple, and the current
row for its thread may be a later rebind. Looking one up at
send time would guess.

`ReplyOrigin` at `rs/agentctl/src/chat_runtime.rs:4168` is
agent, uncertain report, goal, goal failure, or retire. The
four bridge origins are durable in a record this build wrote.
A legacy record with no origin is recognised by old fixed text
in some bridge cases, at
`rs/agentctl/src/chat_runtime.rs:17477`. That text rule keeps
an old notice tagged. It must not become a new author stamp,
because an agent can copy a fixed opening.

Agent origin does not say how the words arrived:

- A block captured from a screen, transcript, or headless log.
- A capture miss posted from the transcript, with a bridge
  warning line in front of the agent block, in
  `rs/agentctl/src/chat_service/reply_source.rs:142`.
- The `chat reply` command. `submit_reply` at
  `rs/agentctl/src/chat_runtime.rs:15932` says plainly that
  neither the request key nor the reply id is a secret. The
  command gathers no caller proof. An explicit state and key
  are used as given.

A bound request holds a target name and token. A bridge-target
request can hold neither, at
`rs/agentctl/src/chat_runtime.rs:3193`. A delivery stamp can
hold the target name at first delivery, with no generation.
Current configuration at send time is not proof after a
repoint, rename, or name reuse. The wire label is the current
configured label, even for a bound reply.

This is the first choice, and it is not a code detail. Is a
command reply authored by the request's durable target, or is
that only routing? My recommendation is honest words first.
Call it proved agent authorship only for a capture from that
agent's own source, or a command caller proved to be that
generation. An unproved command reply is unknown. If the
owner wants the routed name instead, amend the issue to say
attribution, not proof, and keep the origin as command reply
so a reader can tell the two apart.

A capture also needs a stamp at capture time. The bridge
target can move before a held or late reply sends. A bound
thread is command-only today, so capture is mostly the bridge
target, but a forced mode, headless log, or later bound capture
must not change the rule by accident. Name and generation
marker at writing, or current name after a rename, is a choice.
My recommendation is the name and marker at writing. A stamp
is history, and a later registry read can be partial.

### Durable bang and binding notices

`BangPost` at `rs/agentctl/src/chat_runtime.rs:6724` holds
operation, channel, thread, and body. `PendingBindingNotice`
at `rs/agentctl/src/chat_runtime/bang.rs:83` holds transaction
key, operation, and body. Neither holds a kind or origin.
`ThreadBinding` at `rs/agentctl/src/chat_runtime/bang.rs:94`
has no kept unknown keys. An older Rust writer can drop a new
row fact on rewrite. A queued bang file is create-only, but an
older bridge sending it ignores a new key, and a regenerated
pending notice loses a fact held only in the queue file.

The paths are bang answers and refusals, a mention collision,
an already-bound notice, a bind acknowledgement, replaced and
ending notices, rename move and end notices, a dead-binding
sweep notice, an unbind notice, and a rebind notice. All are
bridge words in plain terms. They are not one origin unless a
decision says one bucket is enough. Some prove an exact binding
row. A bang help or refusal may prove none. A replaced notice
is told from other posts by its body today, which is exactly
the text proof this issue must not publish.

### Direct bridge notices

- Relay receipt, at `rs/agentctl/src/chat_runtime.rs:9714`.
  The text can come from a configured relay command. Bridge
  kind is a choice, not a fact from the body.
- Headless approval request, refusal, and decision posts, in
  `rs/agentctl/src/chat_service.rs:8619`. The target label is
  known. No generation is carried.
- Owner alarm, capacity, and gap notices. `Notice` at
  `rs/agentctl/src/chat_service/owner_alarm.rs:103` holds text,
  place, and level only. The poster cannot tell the three
  apart without a new typed kind.
- Capture-miss warnings, through `post_owner_notices` at
  `rs/agentctl/src/chat_service.rs:9427`. A log label is not a
  closed code.
- Repoint notice, in `rs/agentctl/src/chat_service/repoint.rs:299`.
- Stale-composer notice, in `rs/agentctl/src/stale_composer.rs:491`.
  Its body can hold a draft a person typed. My recommendation
  is bridge kind with a stale-composer origin. The bridge wrote
  the notice. The draft inside it does not prove an operator
  author for the whole message.

An alarm repeat can edit one message in place, delete and
repost it, or fall back to a reply. An edit and a delete emit
no posted record today. A repost is a new message. The freeze
must say if an edited message keeps its first stamp, gets no
new event, or needs an edit event outside this issue. My
recommendation is no new event in this issue, and no claim
that a stamp proves the current edited text.

### Roots, publish, trace, and watcher

`BindCallerProof` at `rs/agentctl/src/chat_service.rs:1039`
proves an owner terminal, a proved agent name, or no proof.
Open-thread passes only a label string into the runtime. The
root posts before the binding row and its opened time stand,
at `rs/agentctl/src/chat_runtime.rs:19366`, so the binding id
is not known at the choke point. Choosing the opened time
before the post changes a durable fact to fit an event. My
recommendation is no binding id on that root, unless the owner
wants that timing change by name.

The root words may be owner words quoted by an agent. Caller
proof says who invoked the command, not who composed the
words. My recommendation is kind by proved caller, origin
open-thread root, and unknown for an unproved caller. Operator
then means a proved owner terminal only. A plain shell, timer,
service, or environment name is never operator.

Generic publish at `rs/agentctl/src/chat_service.rs:905`
serves the CLI, trace, and the watcher alarm. It takes no
author. The CLI gathers no caller proof for publish. Trace
knows an agent name at driver start, with no generation in its
arguments. The watcher knows a bridge alert, then drops it.
A safe change makes internal callers pass a typed author and
gives the CLI its own proof gathering. A default operator or
bridge value would lie for at least one caller.

Trace root and entry are separate origins. Trace can be a kind
with an agent name, as filed, or an origin of agent. The filed
kind list says trace, so keep trace unless the owner changes
it. A trace omission note, a daily root, and an entry with a
sent reference still need one rule each.

## `binding.changed`

Sink `Kind` at `rs/agentctl/src/chat_event_sink.rs:111` has
only `message.posted` and `reaction.added`. A sink must name
its kinds. An unknown kind in configuration fails the whole
sinks file, and sinks stay off with a log line. Old
configuration will not take a new kind. New configuration on
an older bridge turns every sink off. A new record queued for
an older running bridge is damaged in its queue, while good
records behind it still go. Opt-in is the standing shape, but
the upgrade order and the operator words are still a choice.
My recommendation is explicit opt-in, no default change, and
no migration. Configure the kind only after both sides know it.

The revision hashes every published fact except time, at
`rs/agentctl/src/chat_runtime/binding_health.rs:377`. It
changes for a binding row, anomaly, target, repoint, registry
status or lifecycle, request count, a request crossing the
stalled bound, and an alias expiring. Notice pending is a row
fact. Parent notified is not published. So `binding.changed`
with a revision is not only a binding write. The name can stand
only if the contract says the document changed, in plain words.

Two honest sources stand:

- **Publisher only, my recommendation.** The running bridge
  already compares revisions. It can queue one wake-up after it
  writes a changed document. This covers admission, unbind,
  rename, open-thread, sweep, repoint, rebind, notice clears,
  registry edits, and time-only facts, with no new lock order.
  The limit is plain. A down or stalled bridge queues nothing,
  a turning loop can take its check interval plus a round, and
  a final check at stop needs a rule. Poll is still truth.
- **Write time.** CLI and runtime writes queue sooner, and a
  down bridge can leave a record for its next run. The writes
  do not share one safe seam. `save_thread_bindings` at
  `rs/agentctl/src/chat_runtime.rs:18953` is called with the
  state lock held, for admission, notice clears, parent marks,
  end, rename, sweep, open, and rebind. Fresh health needs
  config, requests, repoint, and a registry read after the
  bridge lock. Computing it in that save would deadlock, hold
  locks across a registry read, or publish a partial snapshot.
  Repoint writes config and target state, not bindings. Python
  rename writes bindings with no sink code. Each caller would
  need a best-effort step after its locks, and a sink failure
  must never fail the binding write.

The filed words say CLI writes may queue it. They do not say
publisher only is enough. That is an owner or coordinator
choice, because it sets how soon a down bridge case can wake.
It cannot make a down bridge deliver, either way. The queue is
delivered by a running bridge, and age and count drops stand.

Dedupe is its own choice. A revision can go from one value to
another and back, when work leaves and returns to the same
published facts. An event id from the revision alone can drop
the second wake-up as a duplicate. A fresh id per write can
queue many wake-ups for one revision. Queue coalescing needs a
per-sink lock rule beside count drops and the delivery worker.
Consumer dedupe needs a stated window. My recommendation is a
fresh operation id per publisher change, no queue coalescing
in slice one, and a consumer that rereads once per wake-up
burst. The acceptance words, one deduped revision wake-up,
must then say dedupe is at the consumer, or change.

The record shape also needs a freeze. Filed fields are event
id, time, bridge label, channel ids, and revision. Channel ids
are the configured list, not row channels outside it. Bounds
for the list, label, time form, and revision form must be
named. A bridge label is not identity, as above. No binding
rows, paths, tokens, request keys, or free-form words ride in it.

## Vibe-talk trust and stamps

The ingest route has one configured bearer credential for the
deployment. It does not prove which bridge may speak for which
channel. `chat_event` checks Slack id forms, one conversation,
and text bounds. It ignores the bridge label and event id.
Configured-channel dropping happens later. A credential holder
can already push a fake bridge message for a configured
channel. Authorship makes that fake more specific. It does not
create the trust hole.

The freeze must say one of two things. Either the ingest
credential is deployment trust for every configured channel,
with the limit in the guide, or configuration pairs a
credential or claim with channels. My recommendation is the
first for this issue, because the second is a new auth model.
Wrong channel, unconfigured channel, bad id form, oversized
field, open code, and duplicate event id still need checked
rules before a stamp is used.

No author stamp store stands. A pushed message is partial
until a provider read proves it whole. A stamp must survive
that reread under the checked channel and message identity,
without letting text forge it. Retention, cache merge,
duplicate ids with different authors, a late event, a deleted
message, and an edited message need rules. Display needs
#3057 `vibe-talk-binding-health` binding truth before it can
mark a proved author who is not the bound agent. Unknown must
show as unknown, not as the bridge account name in new words.

Provider scope is also a choice. The checked bridge ingest in
vibe-talk is Slack shaped. Agentctl bridges can name other
provider resources. A producer can emit one shape for every
bridge, while a consumer refuses id forms it cannot check.
Say that, or scope the first consumer slice to Slack by name.
Do not guess a provider from an id string.

## Harness facts

No matrix cell changes in this audit, because no code changes.

A code slice must check
`common/docs/agentctl/harness-support-matrix.md` in its own
commit. Capture proof can differ for a pane screen, a
transcript, a headless log, an unknown TUI, and a cloud target.
Caller proof has the standing bind guard limit for an
unregistered unknown harness at a terminal.
Headless approval posts have no pane case. Trace follows a
transcript or event log where one stands. If any branch gives
one harness a proved stamp and another unknown, that is a
matrix cell, not a comment.

## Choices to freeze

1. **Proof or attribution.** Does a command reply name its
   routed target, or only a proved caller? Does capture from a
   screen count the same as a transcript or headless log? My
   recommendation is proof, with unknown for an unproved command
   caller. If routed names are wanted, amend the issue first.
2. **Taxonomy.** Closed kinds and origins for every path above,
   unknown included. Say if bang and binding notices share one
   origin, if a relay receipt is bridge, if a watcher alarm is
   bridge, and if trace stays a kind. Operator needs terminal
   proof in my recommendation.
3. **Durable facts.** What is stored at capture, command store,
   bang queue, and pending notice time? Name at writing or
   current name? Generation marker only, or a raw token in
   private state? My recommendation is name at writing and the
   existing marker form, with no new raw token copy. A new enum
   variant in an old closed enum can make an older reader refuse
   a whole record. Use a separate optional fact whose unknown
   code reads unknown, or state a version rule.
4. **Binding and reply facts.** Binding id only where an exact
   row is proved. Say if a request stores a binding tuple at
   admission, what rebind does to moved and answered work, and
   if an open-thread root has no binding id. A stored reply proves
   its ordinal and replied-to id. Other paths need their own rule.
5. **Wire.** My recommendation is additive author keys in
   `agentctl.chat-event.v1`, absent meaning unknown, because
   proved queue bytes already carry unknown keys through an
   older bridge. Say if a new producer always sends an author,
   what bounds and code forms stand, and if the operation id
   stays in the event id. A new kind is not additive in the
   same way.
6. **Retry and edit.** Same operation, plain retry, top-level
   fallback, legacy wording, in-place edit, delete and repost,
   duplicate event id with different facts, and out-of-order
   delivery. A stamp must follow one message identity. Text
   must never repair a missing stamp.
7. **Wake source.** Publisher only, write time, or both with a
   dedupe rule. Say what a down bridge, final check, Python
   rename, repoint, sweep, admission, notice clear, registry
   edit, and time-only revision each do.
8. **Sink choice.** Explicit opt-in in my recommendation. Say
   the upgrade order, queue age and count rules, dedupe place,
   and what an older bridge does with new configuration and a
   queued new kind.
9. **Trust.** Deployment credential or channel claims, provider
   scope, bounds, closed codes, and duplicate rules. A bridge
   label is not identity in either case.
10. **Stamp store and display.** Identity, merge, retention,
    provider reread, late or dropped event, edit and delete,
    unknown words, and mismatch marker. This needs #3057
    `vibe-talk-binding-health` first.
11. **Python and older writers.** Python producer and sink are
    none. Say if Python rename writes its notice author, and
    what a Python or older Rust rewrite drops. Dropped reads
    unknown, never guessed.

## Slice order after a freeze

1. #3057 `vibe-talk-binding-health`, in its own lane. A wake-up
   needs a list or status to reread. A mismatch marker needs
   binding truth.
2. Daemons proof state. Typed author facts at capture, command,
   bang, and pending notice time, with legacy and older-writer
   fixtures. No wire yet if the wire is not frozen in the same
   decision.
3. Daemons transport and sink. Every production caller passes a
   typed author. No default that lies. Help, guides, changelog,
   matrix, and version in the same commit, by the tool rules.
4. Wake-up, by the chosen source. Sink opt-in, queue drops, and
   upgrade fixtures. A dropped wake-up changes no truth.
5. Vibe-talk checked ingest and stamp store. Wrong channel,
   malformed, oversized, open code, duplicate, late, and
   provider reread fixtures.
6. Vibe-talk display. Unknown, proved, and mismatched author,
   with browser fixtures. Timeline dividers stay out until
   bounded binding-change history stands.

Do not combine slices 2 to 6 in one light commit. The transport
type reaches test transports, guides, and both sides of a trust
boundary. A producer-only field with no checked consumer is a
claim no reader may use.

## Acceptance additions

The first audit matrix stands. Add these current cases:

- Rebind notice, replaced notice, moved work, adopted work,
  answered work, and a crash rerun with no second notice.
- Watcher owner alarm through generic publish, beside a CLI
  publish by a proved agent, a proved owner terminal, and an
  unproved caller.
- Python rename move and end, an older Rust rewrite, and a
  regenerated pending notice.
- Capture miss with a bridge warning line, held reply after a
  repoint, and a command reply by an unproved caller.
- Publisher revision changes with no binding write, a final
  check at stop, a down bridge, and a revision that returns to
  an earlier value.
- New author keys through an older queue reader, new kind in
  old configuration, and a new kind queued for an older bridge.
- Unknown bridge kind in vibe-talk, with no provider stream
  life claimed for it.

## Version, docs, and limits

No version bump, guide change, or matrix cell stands in this
commit, because no behaviour changes. A code commit must bump
the touched tool in every copy, update its changelog and
guides, and update the harness matrix if capture or caller
proof differs by harness. Vibe-talk code follows vibe-talk
version rules in its lane.

Unverified: no cargo, build, test, gate, live bridge, live
registry, sink, or page. Line numbers are for `ae4ca19c8`.
The proxy refusal above means a newer remote main, if one
stood at audit time, was not read here.
