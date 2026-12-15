# Bridge-down alert and authorship: audit and decisions

Date: 2026-12-14. Code inspection only. No live registry was read, and no
build or test was run.

## Verdict

No code slice is decision-free yet.

For #3059 `chat-bridge-down-alert`, the code proves the main gap. A bridge
whose target is unregistered cannot start. The outside watcher checks agent
queues, but not bridge state. Work that never reached a queue is therefore
outside both alarms. A read-only watcher row would still choose the watcher,
the bound, the busy rule, the public row, and the failure meaning. Those
choices are the design, so this audit does not hide them in a light slice.

For #3060 `chat-authorship-events`, the sink choke point exists, but author
proof does not reach it. Several paths cannot prove the filed kind or origin
from durable state today. The wake-up also needs a sink configuration and
trust contract. It should follow #3057 `vibe-talk-binding-health`, and its
rebind case follows #3058 `chat-rebind-thread`.

## Base

- Audited commit: `ecbfe0a7f`, the #3056 `chat-binding-health` slice.
- That commit was not in local `origin/main` at audit time. Local
  `origin/main` was `4cfeb681c`, 26 commits past the common base
  `28d7a5e5c`, at agentctl 0.10.0 rather than this tree's 0.6.0.
- Main overlaps chat runtime, chat service, health, repoint, the agent
  watcher, the CLI, guides, and version files. Recheck every seam below on
  landed #3056. Do not carry this tree's version or guide text forward.
- The issue texts for #3059 and #3060 are the same on that main. Their
  governing plan order is #3056, #3057, #3058, #3059, then #3060. The plan
  says #3059 starts with failure-layer proof and must not build a second
  alarm by accident.

## #3059: proved failure layers

This proves code paths, not which path the incident took. No live state was
read, so unit settings, acknowledgement, and the exact stop time stay unknown.

### The bridge cannot alarm for an unregistered target

`chat run` applies a pending repoint, then requires
`manager.is_headless(target)` at `rs/agentctl/src/chat_service.rs:2513`.
That load refuses an unknown agent. It happens before the provider
subscribes. A restart therefore admits no new provider work and posts no
undelivered warning.

The same check opens each owner-loop pass at
`rs/agentctl/src/chat_service.rs:6667`. An unknown agent is a delivery
error, not the unavailable-client error that `restarts_owner_loop` accepts
at `rs/agentctl/src/chat_service.rs:209`. The process ends rather than
entering the transient backoff. A target removed mid-pass may leave admitted
work first, because the provider worker is separate. The next pass still
cannot reach the alarm.

This exposes a hole in the filed predicate. "Running and missing" is mostly
a brief state. "Stopped with no waiting work stays quiet" also stays quiet
when new provider work was never admitted. Local bridge state cannot count
that work. The owner must decide whether missing target alone alerts, or
whether a failed configured unit supplies that case.

### The in-bridge alarm has other limits

The pane loop calls `owner_alarm_step`. The headless loop does not. It calls
only the reply-window step, which can warn about a full request store. A
headless bridge can therefore hold old work with no undelivered warning.

Where the alarm runs, `OwnerAlarm::due` at
`rs/agentctl/src/chat_service/owner_alarm.rs:460` counts pending and
submitting requests only. Uncertain work is separate. A request with no
reason counts as waiting on a busy agent at
`rs/agentctl/src/chat_service/owner_alarm.rs:258`. The stale cap can rescue
it in a pane loop, but only when that cap is on. The alarm itself can be off.
Outbound off, no channel, or no helper leaves only a log line.

An acknowledgement matches one fingerprint of reason kind and request keys.
New work changes it. But `chat alarm ack` needs a saved in-bridge episode.
A bridge that never reached the alarm has no episode to acknowledge. A due
notice is also counted before posting, as its comment states. A failed post
waits for the backoff, so the saved episode is not proof that a person saw
it. An outside watcher must not suppress its alert on that evidence alone.

### `watch-agents` sees queues, not bridge state

Production `waiting_owner_prompts` at
`rs/agentctl/src/agent_watch.rs:9290` walks registered agents' queues from
`agent_queues` at `rs/agentctl/src/agent_watch.rs:9164`. It does not discover
bridges or read retained bridge requests. A request refused before queueing,
a request in a stopped bridge, and a bound request for a missing agent are
all invisible. Unreadable queue records and records with no queue time are
skipped, so this check can also read as empty rather than could-not-check.

Its episode machinery is still the closest reuse.
`report_waiting_owner_prompts` at `rs/agentctl/src/agent_watch.rs:6437` has
backoff, one live copy, reason-kind change, recovery by withdrawal, check-only
rows, and a pass `ok` effect. It has no acknowledgement.

Its route is not proved live. `notice_route` at
`rs/agentctl/src/agent_watch.rs:4777` skips only the subject and agents jammed
this pass. An unregistered coordinator still wins over a fallback. The send
then fails, the old episode stands, and no code falls through to the fallback
or owner alarm. A stopped record may accept a durable queue entry without
reaching a live coordinator. Registered names alone cannot fix this, because
a live alias is a valid send name but is not a registered name.

The owner alarm bridge is different. `ManagedNotifier::owner_alarm` at
`rs/agentctl/src/agent_watch.rs:10142` publishes through that bridge's
outbound helper directly. The bridge need not run, and its target need not
exist. Broken target and broken outbound route are separate facts. Posting
to the failed bridge's own channel may be the best person route. The issue
text does not settle whether to use or avoid it. Each attempt also uses a new
operation id, so retry and duplicate rules need care.

### `watch` sees configured units, not bridges

The other watcher is not a spare copy. `watch_once` at
`rs/agentctl/src/restore.rs:6839` repairs configured units and writes
`health.json`. It does not discover bridges or read chat requests. Scope
depends on unit configuration, duties, and pins. A unit seen active just
after a start is a healthy row, even if the bridge then exits. Its alert at
`rs/agentctl/src/restore.rs:7625` goes only to a configured coordinator that
the same pass proved alive. It has no notice fallback or alarm bridge.

So the words "watcher" and "health output" do not name one host.
`watch-agents` owns the alarm bridge and owner episodes. `watch` owns unit
repair and `health.json`. Putting facts in either one first is a product
choice, not a neutral step.

### Health, binding health, and stranded do not agree yet

`chat health` probes the runner lease and target at
`rs/agentctl/src/chat_service/health.rs:101`. A missing record, dead pane, or
pane with no harness can be down. It asks Herdr, reads paths and reasons, and
is built as an operator report. A watcher should not copy that whole report
into an alert, and may not want a Herdr probe per bridge per pass.

#3056 is durable record state. Its target can be `running` while the pane is
dead. It can also be `missing` for a live alias, because its narrow registry
read lists registered names and the document compares the stored target name
with them. `chat run` and `chat health` resolve the alias. That case must be
settled before the acceptance line "agree on target state" can pass.

Request terms also differ:

- Binding health undelivered includes uncertain and busy work. Stalled starts
  at 60 seconds and excludes uncertain work. See
  `rs/agentctl/src/chat_runtime/binding_health.rs:52`. It omits reasons by
  design, so it cannot apply the alarm's busy rule.
- The bridge alarm defaults to five minutes, but each run can change it or
  turn it off. That run setting is not in bridge configuration for a watcher
  to read. The watcher queue check has its own five-minute default and can
  also be off.
- `chat stranded` defaults to 30 minutes at
  `rs/agentctl/src/chat_stranded.rs:35`. No reason is not busy there. Its plain
  reader takes no lock and accepts older shapes, but it can quote text, keys,
  and registry detail. Only its narrowed facts could be reused.

"Past the existing alarm bound" therefore names at least three bounds. Using
binding counts alone would alert for a busy agent and for uncertain work that
already has its own report. Using delivery reasons needs a shared predicate,
not a second copy of busy words.

### Discovery is proved, but its public shape loses reasons

`discovery_for_registry` at `rs/agentctl/src/chat_lookup.rs:913` is the right
scope seam. It proves registry and index bridges and names unchecked
evidence. Its public `RegistryDiscovery` at
`rs/agentctl/src/chat_lookup.rs:904` keeps only unchecked paths. Gone,
damaged, crowded, conflicting, and unreadable evidence look alike. A gone
state could make every pass could-not-check forever, or a quiet rule could
hide damage.

A `Candidate` has state, registry, source, and target agent. It has no bridge
name. A registry entry name, state directory name, target, and agent label can
all differ. The filed alert asks for bridge name and allows a path only in an
operator command, so identity needs a rule.

Cost and locking also matter. Fresh binding health reads every retained
request under a shared state lock. The public fresh form can wait behind a
CLI bind that holds the lock across a provider post. The running publisher has
a private try-lock form. A `watch-agents` interval defaults to 60 seconds, but
`between_passes` at `rs/agentctl/src/agent_watch.rs:8590` starts that interval
only when the pass has ended. The real period is pass time plus interval, and
the quick check between passes reads blocked agents only. The pass budget
defaults to 120 seconds at `rs/agentctl/src/cli.rs:1866` and bounds agent
checking only. The serial queue drain after it has per-agent deadlines and no
global bound, and later checks sit outside it too. An agent the budget had no
time for is unchecked, its episodes neither advance nor end, and the pass is
not `ok`. No bridge check has that rule yet. #3056 measured one large release
fixture, not several bridges in a watcher pass. Cadence and budget are their
own decision below, not a detail of the reader.

### Cloud and the two unknowns are not pane cases

"Unknown" names two different things, and neither is a cloud target.

A cloud target is not headless. `chat run` records it at
`rs/agentctl/src/chat_service.rs:2517`, and the pass dispatch at
`rs/agentctl/src/chat_service.rs:6667` sends every non-headless target to the
pane loop. Its in-bridge alarm can therefore run only when that pass reaches a
scan. `chat health` has a cloud branch at
`rs/agentctl/src/chat_service/health.rs:128`: it asks agent status, counts
working, idle, starting, and waiting as alive, and counts an unreadable status
as not alive, not could-not-check. A failed cloud test falls through to the
pane probe. Binding health knows none of this. It has record lifecycle only,
so a running cloud record whose session is gone or unreachable still reads
`running`. In `watch-agents`, running cloud records are split out at
`rs/agentctl/src/agent_watch.rs:9840`, share one fleet listing bounded at 30
seconds, and have their rows replaced. Only local checks become observations,
so no agent episode judges a cloud target. The queue check is adapter-blind,
so a registered cloud agent's queued owner work can still be seen. Work in
bridge state, or work never admitted, cannot. Re-probing cloud status per
bridge would also break the one-listing pass rule. The design must reuse the
pass listing, accept record state only, or state plainly that cloud liveness is
out of scope. Silence would read as cover that does not stand.

An unknown harness (`--harness unknown`, read at
`rs/agentctl/src/chat_service.rs:2521`) is also non-headless and takes the pane
loop. `probe_target` at `rs/agentctl/src/chat_service/health.rs:101` has
headless and cloud branches and no unknown branch. It judges the target by its
pane, and a pane with no detected harness is a problem there. A watcher that
copies that probe may alert forever on the harness kind it was configured to
drive generically. A watcher that skips it leaves its old work uncovered. Say
which facts alert for it: bridge, record, pane, and age need not be one rule.

Unknown health is a result, not a kind. Binding health gives a missing target
only on a complete registry read. Partial or unavailable state gives `unknown`
when the target is not found, and an unmatched token is unknown on a partial
read. Yet every lifecycle word except running and starting, a future word
included, is `not_running` at
`rs/agentctl/src/chat_runtime/binding_health.rs:99`. Unknown must not alert as
missing, stay healthy, or end an episode. A future lifecycle must not be
reported as a proved stop without saying that is the rule.

Any per-kind branch in the fix updates
`common/docs/agentctl/harness-support-matrix.md` in the same commit, cloud,
unknown harness, and headless cells included.

### Scope is one registry, but evidence is not

One `watch-agents` process has one registry. The CLI gives that registry to
both probe and notifier at `rs/agentctl/src/cli.rs:6697`, so its coordinator,
fallbacks, and queues are that registry's. `discovery_for_registry` keeps
bridges whose recorded registry is physically the same one, so a symlinked
spelling matches and another registry's proved bridge is not this watcher's to
report. That is the right default, but it is a scope limit to state, not
host-wide cover. Each registry needs its own running watcher. A bridge in
neither that registry's `bridges/` nor the per-user index is invisible, however
exact a direct health command for its state would be. `chat health` may probe
a differing bridge registry through `choose_registry` at
`rs/agentctl/src/chat_service/health.rs:307`. A watcher must not borrow that
widening and start alerting for a registry whose coordinator it does not own.

Unchecked evidence does not stay inside one registry. An unattributable index
entry or index truncation is attributed to every registry, and one physical
state claimed for two registries is unchecked for both. Without a rule, one
bad index entry makes every watcher could-not-check, and each may raise its own
episode for the same evidence. State whether unattributable evidence fails
`ok`, alerts, or is a row only, and in which watcher. The caps are 256 index
entries and 256 `bridges/` entries, so crowding is a named case, not a larger
silent read.

One watcher per state directory is not one watcher per registry. Two state
directories on one registry, or on two spellings of it, can both check and
alert. The contract must refuse that, dedupe it, or say the operator owns it.
The same choice covers an owner-alarm bridge or a repair command that names
another registry. A repair command must carry the registry it was judged in,
or the reader may repair a same-named agent elsewhere. That path is operator
output, and it must not leak into the notice beyond the command.

### No off switch or row schema stands yet

The switches that stand are not one bridge-alert switch:

- `--owner-stuck-minutes 0` turns the queue check off. At
  `rs/agentctl/src/agent_watch.rs:6445` it clears its reported and backoff
  memory and returns no rows. Reusing it would make an operator who silences
  the queue check lose bridge cover too, with no row saying so.
- `chat run --owner-alarm-after off` is a run setting the watcher cannot read.
  Outbound off is bridge configuration, but it stops posts, not stranded work.
- `AGENTCTL_CHAT_BRIDGE_INDEX=off`, empty, or no known home removes the index
  at `rs/agentctl/src/chat_lookup.rs:167`. Only `bridges/` remains. A watcher
  that does not say so reports a smaller scope as a clean one.
- `--check-only` suppresses sends. It is not a kill switch for discovery,
  locks, or cost, and `--once` is not one either.

Watcher options are parsed once at process start. A unit flag therefore needs
a restart to kill a check that is hanging or spamming, while a registry
setting reread each pass needs an invalid-value rule. Decide the place, the
default, and whether there is a per-bridge opt-out beside a watcher-wide kill
switch. An intentionally stopped bridge is not that opt-out.

Say what off does. A true kill switch reads no bridge state. A softer one may
keep rows and send nothing. Either way the report must tell off from no
bridges, an old watcher, and index off. Say what happens to `ok` and the
`--once` exit, to a live notice, acknowledgement, and backoff clock, and
whether turning it back on alerts at once or starts a new episode. Clearing
memory as the queue check does is a choice, not a default to inherit silently.

The row has no schema to inherit cleanly. The pass report is
`agentctl-agent-watch/v1` at `rs/agentctl/src/agent_watch.rs:62`, and `watch`
health is its own version one. Persisted watcher state carries no schema field
at all. `load_state` at `rs/agentctl/src/agent_watch.rs:8333` falls back to a
default state when the file cannot be parsed, and new defaulted fields are the
standing pattern. An older watcher rewriting that state can drop a new bridge
episode field. One existing ledger sits in its own file for exactly that
reason. So decide the report field and the episode state together: additive
under version one or a new version, a row schema of its own or none, state in
the shared file or beside it, and what an older watcher, a newer row, and an
unknown closed code each do. An absent field, an empty list, off, and
could-not-check are four different facts. A reader must never have to guess
which one it saw, and a state parse failure must not quietly reset
acknowledgement into a fresh spam episode.

### Python: none

No Python code is in either issue. `watch` and `watch-agents` are Rust-only
at `py/agentctl/cli.py:738`, and the Python chat commands have no binding
health, bridge alert row, or event sink. Add no Python watcher, command,
schema mirror, or parity fixture, and state that in help and guides.

None is an implementation scope, not proof that the Rust reader meets no
Python-written state. The editions share bridge files. The reader must state
what a discovered state it cannot prove in its own shapes becomes, and #3060
must state what a Python or older writer does to new durable author facts.
Could-not-check or unknown is an answer. A silent skip is not.

## #3059 decisions

1. **Host and registry scope.** `watch-agents` alone, `watch` alone, or facts
   in one and unit state from the other? My recommendation is `watch-agents`,
   because it owns owner episodes, fallbacks, and the alarm bridge. State
   plainly that unit repair still needs `watch`, that one watcher covers one
   registry, and that another registry, an undiscovered state, and an index
   that is off are outside it. Say who owns unattributable index evidence, a
   state claimed for two registries, and two watchers on one registry.
2. **Predicate.** Does missing target alert when stopped and no work was
   admitted? Do not-running, dead pane, no harness, stalled loop, and full
   request store count, or only missing and old work? Does bound-agent work
   count beside bridge-target work?
3. **Bound and busy rule.** Watcher owner-stuck bound, a new bridge bound, or
   stranded bound? What does zero disable? How do no reason, busy, stale cap,
   uncertain, settled, and future admission times count?
4. **Reader.** Fresh strict state, published binding health, or narrowed plain
   reads? Published state goes stale with a dead bridge. Fresh strict state
   needs a try-lock. Plain reads need coherence rules. A discovered state in
   shapes this reader cannot prove, Python-written state included, is a named
   result, never a skip.
5. **Cadence and budget.** This is its own choice, because it sets how late an
   alert may be and what a pass may cost. Every full pass, every Nth pass, or
   a bridge interval of its own? Never the blocked-agent quick check without
   saying so. Detection latency is the age bound plus pass time plus interval,
   so state it that way, not as the bound alone. Does the check share the pass
   budget, take a sub-budget inside it, or carry its own? Where in the pass
   does it run, given the drain after agent checking has no global bound? Say
   the per-bridge and whole-check caps, how many bridges read at once, what a
   try-lock deferral, a timeout, and a crowding cap each become, and how the
   order rotates so a fixed order cannot starve the tail every pass. An
   unchecked bridge must not advance or end an episode, carry last pass's row
   as fresh, or leave the pass `ok`. `--once` and `--check-only` take the same
   cadence and budget rules, and a cloud status, if used at all, comes from the
   pass listing, not one probe per bridge. Measure several bridges with large
   retained state before naming a default.
6. **Target truth and kind.** Fix or state the alias case. Say whether record
   state is enough, or whether the watcher probes at all. Do not call record
   running live. Answer separately for a pane target, headless, cloud, and an
   unknown harness, and for unknown health and a future lifecycle. Cloud
   liveness from the pass listing, record state only, and out of scope are all
   defensible. An unstated one is not. Update the harness support matrix in
   the same commit.
7. **Identity and row.** Bridge name, channel count, target state, counts,
   oldest age, runner state, and could-not-check codes. Say how gone discovery
   differs from damaged, unattributable, crowded, deferred, and unchecked,
   and whether each changes `ok` and exit.
8. **Row and state schema version.** Additive under the report's version one,
   a new report version, or a row schema of its own? Where does episode state
   live, given persisted watcher state has no schema field and an older
   watcher can drop a new field on rewrite? State absent, empty, off,
   could-not-check, an unknown code, a newer row, and a state parse failure.
9. **Configuration, off, and kill switch.** A watcher flag, a registry setting
   reread each pass, or both, and what is the default? Is there a per-bridge
   opt-out? Do not reuse the queue check's zero, the bridge run alarm, outbound
   off, or index off as if it were this switch. Say whether off reads nothing
   or rows only, how it shows in the report, what it does to `ok`, exit, a live
   notice, acknowledgement, and backoff, what turning it back on does, and what
   an invalid value does. A restart-only switch is a slower kill switch and
   must be named as one.
10. **Route.** Prove alias, registration, lifecycle, and liveness for each
    candidate. Say which send errors fall through, whether the failed bridge's
    channel is allowed, and what no route means.
11. **Episode.** Dedupe key without request keys in the alert, acknowledgement
    surface, backoff, reason change, recovery, and restart. Say how it avoids a
    third warning beside the bridge warning and queue notice, and a second
    episode from another registry's watcher for the same evidence.
12. **Repair.** Health command is exact and carries its registry. Repoint needs
    a new agent, restart needs a unit the watcher may not know, and #3058 is not
    landed. Do not print a command with a guessed agent or unit.

Python is not a thirteenth decision. It is none, as above.

After those choices, the smallest safe slice is read-only bridge rows in the
chosen watcher, with no notice send. It should use discovered bridges, a
try-lock fresh read, closed could-not-check codes, and no text, keys, reasons,
tokens, or paths outside commands. The next slice can add episodes and routes.
A row-only slice before the choices would freeze the wrong public shape.

## #3060: proved seams and gaps

### The sink choke point knows no author

Every successful command-transport post reaches `note_posted` at
`rs/agentctl/src/chat_runtime.rs:4857`, then `record_posted` at
`rs/agentctl/src/chat_event_sink.rs:364`. That is the right last seam. But
`ReplySubmission` at `rs/agentctl/src/chat_runtime.rs:4379` and
`RootMessageSubmission` at `rs/agentctl/src/chat_runtime.rs:4507` carry only
channel, thread where present, body, operation id, and reply metadata. The
sink adds the configured provider sender and a bridge label. That label is the
current target agent name when the sink loads, so a repoint can change it.

Adding an optional author field only there would leave every caller unknown.
Threading it honestly changes every post path and some durable records.

### Durable proof is thinner than the issue

Stored replies have `ReplyOrigin` at `rs/agentctl/src/chat_runtime.rs:4153`:
agent, uncertain report, goal, goal failure, or retire. That does not say
captured block or `chat reply` command. A legacy reply with no origin is
recognised by old fixed text in some bridge cases. Authorship must not turn
that text rule into proof for a new stamp.

A bound request records target agent and token. A bridge-target request can
record neither. Current configuration at send time is not proof after a
repoint or rename. The agent label in the body is not proof either. So a
proved generation marker needs either new request or reply state, or an
unknown result for old and bridge-target work. That is a persisted contract,
with older-writer loss to state.

Other paths need stated codes, not one bridge bucket by default:

- bang notices, replaced and ending notices, and relay receipts;
- owner alarm, capacity, gap, capture-miss, approval, and repoint notices;
- stale-composer notice, whose body can hold text a person typed;
- uncertain, goal, goal-failure, and retirement replies;
- open-thread root, whose words may be owner words but whose caller may be an
  agent or an unproved caller;
- generic publish, which serves an operator command, watcher alarm, and other
  callers without a proved author argument;
- trace root and entry, including a trace post that goes through publish.

The filed kinds are agent, bridge, operator, and trace. They do not say where
unknown lives, whether stale-composer text is operator or bridge, or whether
a watcher alarm is bridge. Origin codes are not listed at all. A closed code
list is therefore a decision, not an implementation detail.

Retries add more cases. A plain-metadata retry and a top-level fallback use
fresh operation ids. An in-place alarm update and a delete emit no
`message.posted`. A replacement post is a new message. The contract must say
whether authorship follows an edited message, and how duplicate event ids
with different author facts are refused.

### `binding.changed` is a new sink contract

Sink `Kind` at `rs/agentctl/src/chat_event_sink.rs:111` has only
`message.posted` and `reaction.added`. A configured sink must name its kinds.
Old configuration will not take a new kind. The design must choose opt-in,
a default change, or migration, and state what an older bridge does with new
configuration.

The queue has count and age drops, but enqueue has no dedupe. One deduped
revision wake-up needs a queue rule or consumer dedupe by event id. CLI writes
must load sinks, compute a fresh revision, and queue after the binding write
without making the write fail when the sink fails. Rename can touch several
bridges. Unbind, open-thread, rename, dead-binding sweep, admission binding,
repoint, and a later rebind do not share one write seam today.

Revision also changes when a request crosses the stalled bound, with no
binding write. A wake-up only on binding writes will not name every revision.
That is safe for poll truth, but the event name and consumer rule must say so.

### Vibe-talk cannot take the new shapes yet

`chat_event` in `vibe-talk/src/slack/tail.rs:359` requires one channel and one
message before it dispatches on kind. A wake-up with channel ids and no message
is refused. It ignores the bridge label and event id. Configured-channel
dropping happens later, but the record itself does not prove which bridge may
speak for that channel.

A pushed message is partial until a provider read proves it whole. No author
stamp store, merge rule, retention rule, or duplicate-event rule exists. The
open-thread mismatch marker also needs #3057 binding truth. Producer-only
authorship before those rules would ship fields no consumer may trust.

## #3060 decisions

1. **Taxonomy.** Closed kinds and origins for every path above, plus unknown.
   Say whether operator needs terminal proof and whether trace is a kind or an
   origin of agent.
2. **Proof state.** What new durable author facts are stored, when, and with
   what older-writer loss? Bound token, bridge target, captured reply, command
   reply, legacy reply, rename, and repoint must each have an answer.
3. **Wire.** Optional fields in version 1 or a new schema? Binding id, reply
   ordinal, and replied-to id only where proved. No request key or raw token.
4. **Retry and edit.** Fresh operation ids, fallback, in-place update, delete
   and repost, duplicate event id, and out-of-order delivery.
5. **Sink choice.** How sinks opt into `binding.changed`, how queues dedupe,
   and which writes queue it. A down bridge may leave it queued past age bounds.
6. **Trust.** Which authenticated route may claim which bridge and channel?
   Closed codes, bounds, provider id forms, and duplicate ids are checked
   before use.
7. **Stamp store.** Identity, cache merge, provider reread, retention, and
   display of unknown or mismatched author. Text never forges a stamp.

After #3057 and those choices, slice by producer proof, wake-up, checked
ingest, then display. Do not start with a transport field that all callers set
to unknown.

## Acceptance matrix, per layer

One fixture per layer, not one happy alert. Each alerting row fails before the
fix and alerts after it. A layer the decisions rule out keeps its row, with the
evidence and the stated limit in place of an alert. No row may pass by reading
a live registry, and no undecided cell may be filled in by the fixture.

### #3059 `chat-bridge-down-alert`

| Layer | Fixture | Must prove |
|---|---|---|
| Bridge start | Target unregistered; bridge stopped; no work admitted | Decided missing-target rule; never healthy from an empty local count |
| Runner and loop | Running, not running, stalled loop, full request store, headless old work | Each in or out of the predicate by name; headless not left to an alarm it lacks |
| In-bridge alarm | Alarm off, acknowledged, snoozed, failed post, new work | Outside alert not suppressed by a saved episode alone |
| Outbound | Outbound off, no channel, no helper, helper fails | Broken target and broken route stay separate facts |
| Work location | Agent queue only, bridge state only, bound agent, never admitted | Queue cover does not stand in for bridge cover |
| Work kind | Busy, no reason, stale cap, uncertain, settled, future admission | Decided bound and busy rule; no second copy of busy words |
| Target | Missing, live alias, not running, dead pane, no harness | Binding health and chat health agree, or the limit is stated |
| Target kind | Pane, headless, cloud gone or unreachable, unknown harness, cloud status unreadable | Per-kind rule; one cloud listing a pass; harness matrix updated |
| Registry truth | Partial, unavailable, unmatched token, future lifecycle | Unknown is not missing, healthy, or recovery |
| Registry scope | Other registry, symlinked spelling, undiscovered state, same name in two registries | One watcher, one registry; repair command carries its registry |
| Discovery | Gone, damaged, unreadable, unattributable index entry, two-registry claim, either 256 cap | Closed code each; one bad entry does not spam every watcher |
| Duplicate watcher | Two state directories, one registry | Refused, deduped, or a stated operator limit |
| Reader and lock | Unreadable bridge, busy state lock, state this reader cannot prove | Could-not-check or deferred; no wait behind a provider post; no silent skip |
| Cadence and budget | Several large bridges, tail bridge, timeout, `--once`, `--check-only` | Named latency and caps; unchecked advances and ends nothing, pass not `ok` |
| Configuration off | Kill switch, per-bridge opt-out if any, index off, queue zero, bridge alarm off, invalid value, re-enable | Off told from empty and old; only the named check stops; episode rule on return |
| Row and schema | Absent, empty, off, could-not-check, unknown code, newer row, older watcher rewrite, state parse failure | Decided version; `ok` and exit each; acknowledgement not silently reset |
| Route | Missing, stopped, alias, jammed, send failure, failed bridge channel, no route | Fall-through by proof; no route still fails visibly |
| Episode | Acknowledgement, backoff, new work, reason change, recovery, restart, unchecked pass | One live episode; no third warning; no spam |
| Quiet and privacy | Healthy bridge, decided stopped case, alert and row text | Quiet where decided; no text, key, reason, token, or path outside a command |
| Python | Rust-only help and guides | None: no Python code, command, mirror, or parity fixture |

### #3060 `chat-authorship-events`

| Layer | Fixture | Must prove |
|---|---|---|
| Durable proof | Bound, bridge-target, legacy, Python or older writer, rename and repoint before send | Proved author or unknown; current configuration is not proof |
| Taxonomy | Every notice, root, reply, publish, trace, and stale-composer path | One closed kind and origin each, unknown included |
| Transport | Captured and command reply, caller with no proof, no channel | Choke point carries proof, never a guessed label |
| Retry and edit | Fresh operation id, fallback, in-place update, delete and repost, duplicate event id | Stamp follows the decided message; duplicates refused or deduped |
| Sink and queue | Sink not opted in, older bridge, queue count and age drops, down bridge | Wake-up loss changes no truth; write does not fail on the sink |
| Binding write | Unbind, rename over several bridges, open-thread, sweep, admission, repoint, rebind | One deduped wake-up where configured, or a stated omission |
| Trust | Wrong channel, wrong bridge, open code, oversized field, bad provider id | Refused before use |
| Stamp and display | Provider reread, dropped or late event, text copying an author header, mismatched bound agent | Stamp kept, unknown shown as unknown, text forges nothing |
| Privacy | Sink and client payloads | No raw token or unneeded request key |
| Python | Rust-only producer and sink | None, with older-writer loss stated above |

## What this audit did not do

It did not read a live registry, unit, bridge, or queue. It did not run the
gate, a build, or tests, because no code changed. Line numbers are for
`ecbfe0a7f` and will move on landed #3056.
