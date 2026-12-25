# Typed assignments in minibeads: the first slice (#3402)

[galaxy-preview mu-suite10] — 2026-12-23

Minibeads tracks the work people plan. It doesn't track who is doing that work right now,
what would count as finished, or which files a worker may touch. Coordinators carry those
facts in their heads and in prose, so the facts drift, and nobody can ask the store what's
actually in flight.

This document designs the first slice of a fix. Minibeads itself learns a second, separate
kind of record: the assignment, one typed record per unit of dispatched work. The slice is a
prototype. It's opt-in, it enforces its own history and nothing outside that history, and the
team building it tries it on its own new work before anyone proposes it to other teams.

Two longer designs stand behind this one. The
explicit subagent lifecycle design works out the states,
the claim rules, and the storage shapes, especially in its sections 8.2 to 8.4. The
approval registry lists the open design decisions
by number. This document takes a conservative, reversible default for every decision the
prototype touches, and a table near the end says which default goes with which number.

One correction shapes everything below, because the settled decision on reuse (D20) is
stricter than a reader might expect. New work gets a fresh, disposable session by default.
Assignment and finish records carry no topic key, no claim that a session should be reused,
no successor named for the sake of a warm cache, and no donation of build output. Continuity
has exactly two routes. A session may come back for the same recorded deliverable, recorded
as revival of that deliverable, or the infrastructure may reuse a warm cache mechanically, in
ways agents can't see and can't plan around. The first slice doesn't even do the mechanical
half. It deletes and recreates.

Prose verdicts get the same treatment. A hand-typed `DONE:` or `BLOCKED:` line verifies
nothing and moves nothing. The typed finish or blocked claim is the door, and the familiar
prose line comes out of that record as a projection for channels that only carry text.

## What the first slice is, and what it isn't

The code lives in minibeads itself, not in a sidecar script that `mb` doesn't know about.
That's the point of the exercise: we want to learn whether the tracker can carry
machine-readable dispatch state well, and a sidecar would teach us nothing about that.

The slice stays small in a few deliberate ways:

- Nothing exists until someone runs `mb assignment init --partition NAME` in a store.
  Ordinary `mb` commands never create, read, or mention assignment state.
- Enforcement stops at the record's own boundary. The history's invariants are enforced,
  because a history that can't refuse an illegal event isn't worth keeping, but nothing
  outside the history is. There's no change to the session manager, no automatic retirement,
  no workspace removal, no service, no migration of any live registry, and no deployment.
  Current work keeps running untouched.
- Each store configures one partition. Dispatch refuses work owned by another partition, and
  the refusal names the partition. An offline claim is refused rather than made tentative,
  which is the simpler of the two honest options. Offline events aren't lost, though: they
  queue in an outbox and revalidate when the connection comes back.

The slice isn't a scheduler, a messaging system, or a sandbox. It doesn't pick workers, it
doesn't carry mail, and its writable-set check happens at the finish door rather than by
containing a process. Each of those limits is stated again where it matters, since a
prototype that quietly implies more than it does will mislead the review that judges it.

## Layers are a contract

The design has three layers, and the layering is a promise rather than an accident of build
order. Each layer makes sense on its own, no layer contains dangling references to concepts
above it, and adding a layer doesn't change what the layers below already mean.

1. **Core minibeads** is the human tracker: issues and comments as readable files.
2. **Typed assignments** add dispatch state on top of the core.
3. **Disk declarations** — writable sets, allocations, and recycling — ride on assignments.

The dependencies point one way. Core code and core output never name assignments.
Assignment records may point at human issues, and the reverse never happens. Disk fields are
optional dispatch facts, so an assignment without them is still a complete assignment, not a
degraded one.

There's no downgrade promise, and this document won't imply one. Deleting the assignments
directory reverses the prototype for us, which makes it a good rollback for an experiment we
own. It isn't a supported downgrade path for anyone, and nobody should build on it as one.

Going up is the direction that matters. The prototype doesn't have to implement in-place
upgrade as a polished feature, but it must leave a clean path along which a basic team later
adds assignments, then disk declarations, without rebuilding the team, its store, or its
history. In practice that means three things. Initializing assignments works on a store that
already holds human issues, and a test proves it. Assignment identifiers and configuration
don't collide with anything the core owns. Disk declarations arrive per assignment, so no
store migration stands between an assignments-only team and its first writable set. Allocations
and recycling also need a scratch root, which an in-place re-init adds to the configuration
without rewriting a record; the evals below say which of these steps they walk and which they
don't.

## Storage: separate collections, not tags

Human tasks and operational dispatches could share one collection, distinguished by a type
field or a tag. We won't do that. The two kinds of record have different writers, different
lifetimes, and different readers, and a tag is exactly the kind of distinction that a tired
query forgets. They get separate collections instead:

```
.minibeads/
  issues/                      # human plans and tasks, readable markdown, untouched
  comments/
  assignments/                 # operational dispatches, typed, their own collection
    config.json                # fixed: partition, retention policy, creation facts
    records/<assignment-id>/
      events/<event-id>.json   # append-only, one admitted event per file
    claims/<assignment-id>.json  # the mutable claim, written only under the store lock
    outbox/<op-id-hash>.json   # queued intent that hasn't been admitted yet
```

Every collection that grows gets its own directory, so fixed configuration never sits among
hundreds of records. Assignment code never writes a human issue file. `mb list` doesn't show
assignments, and `mb assignment list` doesn't show human issues except as optional task
references. A test proves both directions, and it also proves that human issue files come
through a full assignment lifecycle byte-identical.

Closed assignments stay where they are. Pruning them takes an explicit command, and in this
slice `mb assignment prune` is a report-only dry run: it says what would go, and it deletes
nothing. History that disappears on a timer would make the exit review impossible, since the
review replays exactly the records a timer would have eaten.

The split inside the assignments directory follows the design's central observation. Almost
everything about a dispatch is history, and history only grows: events are append-only files,
one per admitted event. The claim is the one fact that genuinely changes, because who holds
the work now replaces who held it before. That single mutable fact gets its own small file and
the store lock, which the next sections describe.

## States, events, and the fold

An assignment moves through a fixed set of states, taken unchanged from the lifecycle design.
Each active state implies who owes the next move, which is what makes the record useful to a
coordinator rather than merely tidy:

| State | Meaning |
|---|---|
| `queued` | Filed and dispatchable; nobody has claimed it |
| `working` | A worker holds it and owes the next move |
| `waiting-event` | The worker waits on a named machine event, such as a validation run |
| `blocked-actor` | A named party must act or decide |
| `ready-review` | A result exists and a reviewer is owed |
| `ready-gate` | Reviewed, or review waived; validation is owed |
| `landing` | Submitted for landing, however the project lands work |
| `finished` | The worker's part is done and proven; the item may not be closed yet |
| `closed` | Landed, deployed, or delivered, by kind of work, or explicitly disposed of |
| `released` | Given back cleanly, with branch and handoff preserved |
| `abandoned` | The owner died; salvage is done or held for triage |

`parked` and `freed` aren't assignment states. They describe sessions, and a parked session
usually holds a waiting or finished assignment. Keeping session words out of the assignment
record is what stops the record from absorbing facts that other tools check better.

Transitions live in one declarative table in the code. The table is data, the fold and the
finish door both consult the same table, and its hash is recorded in the configuration and in
events. A status the table doesn't allow can't be stored into existence. This slice ships one
interpreter, in Rust; the decision table records that as the prototype's D5 default rather
than pretending the wider question is settled.

Identifiers get strong types instead of bare strings: assignment, operation, event,
deliverable, and partition identifiers, plus epoch, claim generation, and sequence. The event
identifier derives from the operation identifier alone. A retry is therefore the same event,
which is what makes retries safe, while a different payload under an operation that's already
spent is a named conflict rather than a quiet overwrite.

Every event carries the same envelope. It names its schema (`mb-assignment-event/1`), its
event, operation, and assignment identifiers, the epoch, the claim generation that admitted
it, and a sequence. The serializer assigns the sequence under the lock, so an event still
sitting in the outbox doesn't have one. The actor is a registry identity, a digest of the
agent generation, and an optional display name — never a raw token or session identifier,
because names get reused and secrets don't belong in history. A `recorded_at` timestamp helps
people read the record, and the fold never orders by it, since clocks on different machines
disagree. The envelope finishes with a typed kind and payload, a canonical SHA-256 hash, and
any unknown fields, captured so they survive a rewrite. A newer schema version refuses
mutation, and the refusal names the version.

The event kinds cover creation with its dispatch facts, dependency changes, the history of
the claim (claimed, renewed, released, taken over), state transitions, evidence and
deliverables, finish and blocked claims, conflicts, reopening, the terminal states,
recycling, and linked messages. Whether transitions are one generic kind or several named
ones is an implementation choice; the table governs either way.

Creation records the dispatch facts: an optional reference to a human task, the partition,
the role, retention (`pinned` or `ephemeral`, with ephemeral the default), a standing flag
that stays separate from retention, the fresh-session expectation, the deliverables owned or
continued, the writable-set declaration as policy data, allocation identifiers and lease, and
the initial dependencies. Continuing a deliverable is the same-deliverable revival record,
and it's the only continuity the record can express. There's no topic key, no successor, and
no reuse flag. A test asserts that the serialized form can't carry them, and the door refuses
those keys by name, because unknown-field capture mustn't become a way to smuggle in fields
we deliberately left out.

A few rules give the history its spine:

- Dependencies are assignment identifiers, so the operational graph stays operational. The
  store admits edges under the same lock as claims, which serializes cycle checks. If a cycle
  turns up in history anyway — someone hand-edited files — the record quarantines it: the last
  acyclic set stays readable, and the cycle reads as a named conflict.
- Readiness is derived, never stored. Work is ready when it's queued, nobody holds an active
  claim, and every blocker is `closed`, not merely finished. A finished blocker whose change
  never landed is precisely the mistake this rule exists to prevent.
- Evidence and deliverables only grow. Corrections supersede by pointer instead of editing,
  and reopening starts a new epoch over the same evidence. A deliverable's identity is a
  stable identifier rather than a commit hash, and heads append to it as lineage.
- The fold is deterministic. The same set of admitted events folds to the same state in any
  arrival order, with duplicated delivery and skewed clocks. An illegal sequence reads as a
  named conflict with the last legal state still readable, never as a store that won't load.
- People keep their own facts. When someone closes, reopens, or deletes a referenced human
  issue, the assignment side observes rather than mutates: active work gets a conflict finding
  with a holder, deletion tombstones the reference, and nothing recreates the task.

## The claim serializer

One authority decides who holds what, and in this slice it's local. Minibeads already has a
coarse store lock, an exclusively created process-identifier file, and that lock serializes
claims, dependency admission, sequence assignment, and outbox admission. A coarse lock is
honest here because the rules span records: per-record versions can't refuse a cycle built
from two assignments, or one worker claiming two assignments at once.

The claim record itself is small: the holder (registry, generation digest, display name), a
generation that only grows, the claimed-at and until times, and the operation identifier. The
rules around it matter more than the fields:

- One active assignment per worker by default. Coordinator and standing exemptions are
  explicit configuration, never inferred from names, because a name that looks like a
  coordinator isn't evidence of anything.
- Expiry makes a claim contestable, not free. The holder is usually alive, perhaps deep in a
  long validation run, so takeover requires the expected generation and raises it. Events
  admitted under a superseded generation can't move the assignment, whenever they arrive.
- Only the current holder, at the current generation, may renew or release.
- Offline claims are refused. Offline events queue in the outbox and revalidate against the
  current generation and epoch on reconnect, or they become named conflicts.

A claim is final inside its partition the moment the atomic write lands. Cross-machine
visibility is a different story, and the command line says so plainly instead of letting
"claimed" imply more than it means. There are four moments, and conflating them is how two
machines end up believing they hold the same work:

1. The atomic rename makes the claim visible in that checkout. The file's contents are synced
   before the rename while the directory isn't synced after it, so a power loss could still
   lose the rename itself.
2. A git commit makes the claim durable in that checkout's object store and visible to nobody
   else.
3. A successful push is the first moment another machine could see it. The push is also the
   compare-and-swap: a rejected push means someone else's claim landed first.
4. Each other checkout sees the claim only when it fetches and reads again. A push notifies
   nobody, so freshness elsewhere is bounded by fetch habits, not by hope.

The partition is what makes this shape sound rather than lucky. A store claims only the work
it owns and refuses the rest by name, so an unpushed claim is final where it matters and merely
unpublished elsewhere. Work crosses a partition as a handoff between coordinators, with the
history travelling by git and the claim taken under the receiving store's lock. The price is
real: ready work in one partition can't use idle capacity elsewhere until someone moves it.
The counters section says how we'll know whether that price is too high.

## The finish door

Work ends through `mb assignment report --kind finished|blocked|waiting`. The verb is
`report` rather than `finish`, because the registry reserves `finish` for the workspace, and
one word doing two jobs is how people delete the wrong thing.

A finished claim is typed, and it carries what a reviewer would ask for anyway. It names at
least one deliverable reference, or an explicit non-code output for research and reports. It
points at a handoff and at validation runs — pointers, not outcomes, because the assignment
record shouldn't restate facts the validation system owns. It declares the outputs collected.

The guards split into two honest halves. Some the prototype can check itself, and it does: no
live direct reports recorded against this assignment, where children are assignments naming
this one as parent and not yet in a terminal state; a recorded writable-set check result; and
a current claim generation. Others it can't check in this slice, such as a workspace audit,
queue emptiness, or a pushed head. Those are recorded as unverified pointers with holders,
never as passed. A guard that reads "unknown" as "fine" is worse than no guard, because it
teaches people to trust it.

Refusals are part of the record. A refused finish claim stays in history with the missing fact
named, and the command exits 75. The next person can see what was missing and when, instead of
guessing why a worker went quiet.

Blocked and waiting are their own reports, and neither is finished. A blocked claim names the
actor who must act, what's needed, whether that actor is alive, dead, or unknown, and timer
policy as data. A waiting claim names a real event identifier, because waiting on nothing in
particular is just idling with better manners. A manager who waits on a validation run keeps
its reports; losing a span of responsibility to a timer would be an accident pinned by a test,
not a decision anyone made.

The command prints the `DONE:` or `BLOCKED:` line for prose channels, generated from the typed
record. People and older tools keep their familiar signal. The signal just stops being the
source of truth.

## Writable sets and recycling

Disk declarations form the top layer, and the prototype applies them only to its own
subagents. At dispatch, an assignment may declare a writable set: path prefixes, a byte bound,
and an allocation lease, all as policy data rather than constants.

`mb assignment check-writable` verifies a path list — or a name list from git status or diff —
against that set, and it records the verdict as evidence. Paths outside the set are named
refusals, not warnings. A warning nobody has to answer is a log line, and this design has
enough of those already. It's worth saying plainly what this enforcement is: the slice checks
and refuses at the finish door. It doesn't sandbox processes, and it can't stop a write while
the write is happening.

Recycling is deterministic and boring on purpose. The prototype deletes and recreates; there's
no warm pool, and any pool would have to earn its keep from measurements later.
`mb assignment recycle-plan` prints exactly what would be removed for a finished and harvested
prototype allocation, and why removal is safe: the allocation's own identifier, a terminal
state, and harvest evidence. Execution in this slice covers only allocations the prototype
itself created under its own scratch root, and execution rechecks the plan rather than trusting
an earlier printout.

Uncertainty keeps data. Unknown or unsure data stays and gets reported, because a prototype
that deletes first and explains later won't survive its own exit review. A pinned record whose
lease expires alarms its holder and quarantines for a named decision. Nothing pinned gets
salvaged or deleted unattended, since pinned work is exactly the case where someone said the
data matters.

## What Beads and Gas Town do, from our own corpus

Gas Town is the closest public system to ours, and its tracker, Beads, is where its dispatch
truth lives. Before borrowing or refusing anything, the evidence boundary needs stating.
Nobody here has run Gas Town or its successor, Gas City. What follows comes from readings of
their code and documents at pinned commits, in the
November comparison, *agent-utils vs Gas Town: functionality and architecture* (2026-11-01), the
December Gas City experiment design, *Running a subteam as Gas City* (2026-12-16),
and the dispatch design that distilled both. The December author verified a release tarball's
checksum without executing it. Where the corpus doesn't establish a fact, this section says
the fact is unknown rather than filling the gap from memory.

### One record kind for almost everything

The corpus shows Gas Town taking the opposite choice from our storage layout. Beads isn't a
tracker beside dispatch; it's the dispatch truth, and mail, escalations, agents, and roles are
beads too, in one Dolt database served per town (November comparison, core model and section
4.1). A worker — a polecat, in their vocabulary — keeps a persistent identity as an agent bead
with a curriculum vitae, while its sessions and worktrees stay ephemeral. Human plans and
operational state therefore share one record kind and one database, with the distinction
carried inside the records rather than by separate collections.

The corpus is thinner on exactly how that distinction is encoded, and honesty matters here
because categorization is the question this section was asked. What the readings establish is
a list of mechanisms rather than a taxonomy:

- **Statuses in categories.** Beads offers ready, claim, and close, with leases,
  compare-and-swap guards, custom statuses grouped in categories, and a `hooked` status
  (dispatch design, section 2). The corpus doesn't record the full status list or the
  category names.
- **Hooks.** Each agent has a hook, its pinned work bead, and dispatch pins a bead there in one
  command that binds task, worker, and session. The pointer is data; obeying it — "if there is
  work on your hook, you must run it" — is an instruction to the agent.
- **Batches and dependency kinds.** Convoys track beads across projects and land when their
  issues close, with stall detection for one convoy kind. Epics and dependencies are tracker
  features, and dependency kinds include gates. What a gate actually evaluates is unverified in
  our sources; a recollection about timers and external runs was labelled as recollection, so
  this document doesn't rely on it.
- **Workflow templates.** Formulas are workflow templates, molecules are their tracked step
  chains with checkpoint recovery, and wisps are ephemeral instances. Whether a step can be a
  command that code runs and checks, rather than prose an agent performs and marks done, is
  unverified.
- **Mail and escalations as records.** Durable mail is beads with two-phase acknowledgements,
  and escalation is a command with severity routing and re-escalation. The corpus doesn't
  record the escalation schema, who severity routes to, or what a role bead contains.
- **Attribution on every record.** An actor variable stamps every bead and event, and it also
  serves as the git author name. Identity is ambient, though: environment variables and the
  working directory, used for attribution rather than enforcement, with fabricated identity
  listed in their own documents as an open threat.
- **A data lifecycle.** Records move through create, live, close, decay, compact, and flatten,
  with JSONL exports for disaster recovery. The corpus doesn't say what makes a record decay,
  or what flatten discards.

Gas City complicates the "everything in one database" picture in an interesting way, and the
December reading caught the code ahead of the documents. On main, a new city splits its five
infrastructure classes into a local SQLite store and keeps only work in Dolt. The corpus doesn't
name those five classes, so we can't say whether they're the same boundary we'd draw. Wisps live
in ignored tables that aren't in commits or pushes at all, which means ephemeral workflow state
doesn't travel and doesn't survive the way work does. Gas City also offers a file-based store
option. A compactor collapses history every two hours once a database passes a few thousand
compactable commits, because every bead mutation creates a commit.

A few other facts stayed unknown despite the readings. Whether the everyday human listing hides
operational beads by default isn't recorded. Whether a bead closes at submission or at merge
stayed unverified, so neither system gets cited here for close semantics. Capacity-limited
dispatch, a merge queue agent, and a live problems view are established as features, while the
merge queue's batching wasn't verified working.

### What we adopt, and what we don't

The ledger is the idea worth taking. Work that always has a holder, a timer, and a queryable
state attacks a measured local pain, since finished-but-unlanded work can sit today while the
coordinator is the only place that knows. The record kind, the database, and the patrol don't
come with it.

| Their choice | Our call | Why |
|---|---|---|
| Tracker drives dispatch; work in flight is a query | Adopt | The missing join; minibeads gains it directly |
| Dispatch binds task and worker in one command | Adopt, in shape | Typed dispatch facts; effects stay journaled intent, not one transaction |
| Compare-and-swap claims with leases | Adopt locally | One store lock serializes claims inside a partition |
| Derived readiness over dependencies | Adopt | Stored readiness becomes a projection someone trusts |
| Persistent identity, ephemeral sessions | Partly adopt | Stable deliverables and generation digests; no persistent worker identity to reuse |
| Attribution on every event | Adopt, stronger | Registry plus generation digest, not ambient environment strings |
| One record kind for tasks, mail, roles, agents | Reject | Separate collections; a type tag is what a tired query forgets |
| Mail and escalations as tracker records | Reject | Durable inboxes already exist; shared identifiers link them (next section) |
| Custom statuses in categories | Reject for now | One declarative table; invented statuses can't be stored into existence |
| Hook obedience as agent instruction | Reject as enforcement | The claim is data, and coded guards check it; prose moves nothing |
| Convoys that close when children close | Defer | Readiness and no-live-children first; automatic closing needs its own evidence |
| Formulas, molecules, checkpointed steps | Defer | Real value for repeatable procedures, but step semantics are unverified in our corpus |
| Wisps in ignored tables | Reject | Ephemeral work still gets durable history; the outbox survives until acknowledged |
| History compaction, decay, flatten | Reject in this slice | Append-only history, explicit report-only prune; the exit review replays records |
| A database server per town, failing fast when down | Reject for now | Infrastructure before dispatch; counters may argue for a graduation later |
| Supervision by patrolling agents | Reject | Deterministic programs supervise; models cost tokens while idle and may patrol badly |
| Fail-closed reclaim with an explicit force path | Partly adopt | Fail-closed yes; no force path, and unsure data stays |
| Capacity-limited dispatch, live problems view | Defer | Worth wanting once the records exist to query; not needed to prove the records |

Two entries deserve a sentence each, because the table compresses them hard. Gas Town's
dispatch isn't atomic where it counts for us either, since a terminal session and a worktree
can't roll back with a database transaction. One command can still record one journaled intent
before it acts, and that's the shape worth copying. The cleanup comparison runs the other way:
Gas City's shipped formulas force-remove worktrees without dirty or unpushed checks, so adopting
either system would leave the strict disk work ours to build anyway.

## Messaging stays separate

No mail goes into minibeads. That choice needs defending properly, because Gas Town gains real
things by putting mail in Beads, and pretending otherwise would price the comparison
dishonestly.

### What one store buys them

A single database answers what's in flight in one query. Hooks, mail, escalations, and
dependencies are rows rather than joins somebody maintains, and there's no projection to go
stale because there's no second record to project into. Transactions can cover claims,
dependency edges, and global rules together: a dispatch that claims work, adds an edge, and
files the mail can land all at once or not at all. Unread mail keeps surfacing in the
coordinator's hook on later turns, so a lost nudge doesn't lose the message — the December
reading called that property the reason mail beats the flashier options in their system.
Nobody designs an outbox, a conflict table, or an adapter, and a new user gets roles, tracker,
and patrol in one install.

The price is in the same corpus. One Dolt server per town serves everything, there's no embedded
mode, and the tracker fails fast when the server is down. Gas City's topology is more moving
parts than "one database" suggests, at roughly a proxy and database child per project, with
local authentication that's barely there. History needs compaction, automatic corruption
recovery loses up to six hours and says so, and there's no live replication: push and pull of
committed history, fast-forward only, with divergence stopping the patrol. Evaluating agent
management means adopting the tracker and its database, so a team whose work lives elsewhere
keeps a second record or migrates.

### How linked stores regain most of it

We already run durable inboxes with exactly-once habits the corpus found missing on their side,
where acknowledgements are idempotent but sends aren't, and an HTTP idempotency cache lasts
half an hour in memory. The design therefore links rather than merges:

- Assignment events carry message identifiers. A `message-linked` event names the inbox, the
  message, and its purpose — brief, blocker answer, revocation, or report.
- Brief and report text carries the assignment identifier, so the link reads in both
  directions even for a person holding only the message.
- Joint query becomes a join by identifier. The roster asks the assignment store what's in
  flight, then reads the linked messages from the inboxes that own them. Purpose tags mean the
  query doesn't have to guess which message was the brief.
- Ordering comes from the assignment history, which is the record that actually needs an
  order. The serializer assigns each admitted event a sequence, so "the blocker answer arrived
  before the finish claim" is a sequence comparison. Mail keeps its own delivery order inside
  each inbox, and the link event is where the two orders meet.
- Recovery replays without resending. The outbox survives until a read-back acknowledges each
  entry, and replay skips mail whose identifier is already linked. A crash between sending a
  brief and recording the link replays into a receipt query rather than a blind resend, which
  is the same discipline the inboxes already use.

### What we don't fully regain

Three properties don't come back, and the review should hold us to naming them.

First, there's no atomic transaction across the two stores. A crash can leave a claim admitted
with its brief not yet sent, or a brief sent with its link not yet recorded. Journaled intent
plus replay makes both states recoverable and visible, but "recoverable" isn't "impossible,"
and the intermediate states need names, holders, and tests that a single database wouldn't.

Second, there's no single snapshot. A roster query reads the assignment store and then the
inboxes, so the answer can mix two moments: a message linked a second ago may not appear, and
a message just archived may look present. For a coordinator's roster that's tolerable, and the
query can say how stale each half may be. It wouldn't be tolerable for a guard, which is why
guards in this design check one store's facts and record what they saw.

Third, referential integrity isn't enforced by any store. A linked message can be deleted or
expire on the inbox side, and the assignment history will point at something that no longer
reads back. The design treats that as a named finding rather than corruption, and identifiers
themselves are never reused. Backup and restore also stay two operations with two moments,
where one database has one. These are the costs of keeping the tracker optional and the inboxes
durable on their own terms, and this slice pays them knowingly.

## Defaults for the open decisions

The approval registry numbers its decisions, and a prototype shouldn't settle any of them by
accident. The tables below map every decision this slice touches to a conservative default and
say why the default is reversible. Decisions the slice doesn't touch aren't listed, and
"untouched" in a cell means the prototype deliberately builds nothing there. Nothing crosses
an irreversible boundary, and nothing reaches a live team, on a guessed default.

| # | Question | Prototype default | Why it's reversible |
|---|---|---|---|
| D1 | Which hold did orientation teaching lift? | Teaching only; prose moves no state | Records don't depend on teaching wording |
| D2 | Approve the lifecycle, and how far? | Reporting level: history enforced, nothing outside it | Opt-in store; manual work succeeds on core grounds |
| D3 | Is the assignment the right join? | Yes; one active per worker, exemptions in config | Dispatch facts on one record; exemptions are data |
| D4 | Where does the library live? | In minibeads itself, for this prototype | One collection to move; no other tool imports it yet |
| D5 | One table, how many interpreters? | Table as data, Rust interpreter only, hash recorded | Data table keeps a second interpreter possible |
| D6 | Does non-code work join? | Yes; explicit non-code output at the finish door | Same record; no second track to merge later |
| D7 | Order against the Gas City experiment | Reporting records first | Records double as the experiment's baseline |
| D8 | How much may code do alone? | Nothing outside the history; it tells a holder | No automatic transition to unwind |
| D9 | Grace, TTL, and timer numbers | Policy data in config, no constants | Numbers change without touching history |
| D10 | Who closes issues? | People do; the record only observes | Assignment code never writes human issues |
| D11 | May a red gate revive automatically? | No; a person asks, revival names the deliverable | Revival stays an explicit, recorded act |
| D12 | May tree equality carry a verdict? | Never; validation pointers name exact runs | Pointers don't claim outcomes |
| D13 | Deliverable view in the first slice? | No view; list and search prove the record | A view can read the same record later |
| D14 | Full teaching once per session? | Untouched; no teaching in records | Envelopes carry facts, not instructions |
| D15 | Permalink in every chat header? | Untouched | Records carry identifiers, not links to threads |
| D16 | Watcher notices drop standing advice? | Untouched; findings name holders instead | Advice wording lives outside the record |
| D17 | Ejection report inline or by path? | Pointers, with the verdict named | Evidence grows by reference, not by copies |
| D18 | Universal caller lookup? | Explicit identifiers in every record | Lookup can be added above explicit facts |
| D19 | Measure before trimming prose? | Measure; counters from the first dogfood | Nothing trimmed on a guess |
| D20 | Replace against teardown — settled | Fresh session; no topic, successor, or reuse fields; delete-and-recreate | Settled, not a default; warmth stays invisible infrastructure |
| D21 | Lease expiry for a pinned record? | Alarm the holder and quarantine; no salvage | A named decision can always act later |
| D22 | Does waiting finish a manager? | No; waiting and blocked keep their reports | Spans aren't lost to a timer |

The disk and coordination decisions mostly bound what the prototype refuses to do. That's
still worth writing down, because a recycling command is exactly where a prototype could
quietly inherit a policy nobody chose:

| # | Question | Prototype default | Why it's reversible |
|---|---|---|---|
| D23 | Top coordinator boxed or allowlisted? | Nobody gets boxed by this slice | Writable sets cover the prototype's own subagents only |
| D24 | Unsure data: leave or delete? | Keep unknown or unsure data, and report it | Kept data can be salvaged later; deleted data can't |
| D25 | What does "unlimited" inner Eden mean? | Untouched; byte bounds are per-assignment policy | No checkout model baked into records |
| D26 | Caches rebuildable-with-cost? | Recycling covers only the prototype's own allocations | Shared caches never enter the plan |
| D27 | Cold-cache cost of enforcement? | No warm pool; the dogfood log records the cost | Delete-and-recreate is the correct baseline |
| D28 | Wrapper relay for headless confinement? | Untouched; checking at the door, not confinement | No process model to replace |
| D29 | Two corrections to damaged messages? | Neither cited as policy here | Defaults above stand on their own reasons |
| D30 | Coordination slices 2–3, a notice store? | No notice store; findings live in assignment history | History can feed a notice store later |
| D31 | Parking and notice numbers? | Timer policy as data; no numbers adopted as constants | Settings change; history doesn't |
| D37 | Version-skew shape? | No shape chosen; newer schema refuses by name | Old readers stop instead of guessing |
| D38 | Retire the older Herdr aliases? | Untouched; no alias changes | New verbs sit under `mb assignment` |
| D39 | Which local-ci-hub surface wins? | Untouched; validation stays a pointer | Pointers don't pick a surface |
| D40 | Split a deploy script or add subcommands? | Untouched | Nothing here invokes it |
| D41 | Launchers for experimental tools? | No new launcher or packaging promise | The prototype rides the existing `mb` |
| D46 | Scoped non-use proof for removal? | No removal proof claimed; plan rechecked at execution | Own scratch allocations only |
| D47 | Per-slot image path, kernel authority? | Not pursued | Recycling needs no root authority |
| D48 | May expiry stop mail? | Outbox entries survive until acknowledged; nothing expires silently | Preserved intent can be inspected or dropped by a person |
| D49 | Central build, gates refusing a miss? | Untouched; no build publishing in this slice | Records don't name build locations |
| D50 | Who serializes claims; where's history? | Local minibeads, one partition; history append-only beside it | Counters decide graduation; files stay readable |
| D51 | Optional batteries, levels, clean evals? | Core independence treated as an invariant, with layered evals below | Levels only add; the path up stays clean |

D51 carries the layer contract from earlier in this document, so its cell deserves expansion.
The registry asks whether clean-environment evals should gate a release, with core, reporting,
and full strict as levels of enforcement. The prototype answers in the same spirit and adds the
ordering: core tracker alone, then assignments, then disk declarations, each coherent alone and
none changing the meaning below. There's no downgrade promise attached. Deleting the
assignments directory is our experimental rollback, and the evals exercise it as rollback
rather than advertising it as a supported way down.

Three defaults differ from the registry's recommendations, and a reader comparing documents
should find the differences named here rather than discover them. D4 recommends a library beside
the queue code, while this prototype puts the code in minibeads, because learning whether the
tracker can carry dispatch state is the experiment. D5 recommends two interpreters over one
table, while the slice ships the Rust interpreter only and keeps the table as data, so the
second interpreter remains possible without being pretended into existence. D24's registry
default salvages unsure bytes and then deletes them, keeping only unattributed roots. The
prototype is more careful than that: it keeps unknown or unsure data and reports it, since its
recycling covers only allocations it created itself.

## Counters, and what would change our minds

Local and partitioned is a starting shape rather than a conviction. Our teams already split
work by machine more often than they contend for one task, and the partition's refusals make
the boundary visible instead of hopeful. A lead store or a database bought now would be bought
against a guessed contention rate, and both are hard to give back once work depends on them.

So the counters arrive with the first dogfood, each with its denominator and an attribution,
because "work waited" isn't evidence against a partition when a person was holding it.
`mb assignment counters` derives what it can from history — ready-to-claim durations, partition
handoffs, duplicate and stale claim refusals, finish refusals, offline conflicts — and it says
what it can't. Ready work beside idle capacity and coordinator attention need observations this
slice doesn't have, so the dogfood log records those by hand, with receipts.

The starting thresholds come from the lifecycle design's section 8.4, unchanged. Nobody has
measured a single one yet, and crossing one starts a decision rather than winning it:

| Counter | Threshold that should reopen D50 |
|---|---|
| Ready work waiting beside idle capacity | Unclaimed over 4 hours beside at least 2 idle workers elsewhere, on 3 or more days a week, two weeks running; human holds excluded |
| Ready to claim | A p90 over 1 hour that the partition explains, over at least 50 dispatches |
| Handoffs across the partition | Over 20% of dispatches crossing, or a median crossing over 30 minutes, over two weeks |
| Duplicate and stale claims | One duplicate active execution is a defect to fix immediately; otherwise over 2 rejected tentative claims a week, or over 1% of claims |
| Coordinator attention | Over 30 minutes a day on average, or over 10 interventions a week, over two weeks |

Which graduation follows depends on which counter crossed. Waiting beside idle capacity and
expensive handoffs argue for a lead store that serializes claims for the whole team. Duplicate
claims argue that the partition isn't being obeyed, which a database won't fix on its own.
Wanting history where outsiders read it argues for a hosted tracker whatever the counters say,
and that should be chosen for its own reason rather than dressed up as a scaling answer.

### When files stop being enough

A different question runs underneath D50: whether low-level state should move to an append-only
journal, in a binary encoding or SQLite, with minibeads as the high-level view. Switching
wouldn't be failure. The history encoding is the part every shape shares, and the dogfood log
records the friction that would justify the move, so the decision can rest on receipts instead
of taste. Friction worth counting includes:

- **Fold cost.** Reading a store means reading many small files. If fold time, measured in
  processor time rather than wall clock on a hot machine, grows until roster queries feel
  broken, the file-per-event shape is the suspect.
- **Lock contention.** The coarse lock serializes claims, edges, sequences, and outbox
  admission. Repeated waits or refusals under ordinary dispatch load, rather than under a
  synthetic hammer, would argue for a store with real transactions.
- **Git noise and merge pain.** History travels by git, and many small files mean many small
  diffs. Frequent merge conflicts in assignment paths, or reviews buried in record churn, are
  costs the journal shape exists to remove.
- **Hand-edit conflicts.** Readable files invite edits. A few named conflicts prove the
  conflicts work; a steady stream suggests the low-level state shouldn't be lying around in
  editable form.
- **Query shape.** Joins the roster needs today are small. If questions like "everything blocked
  on this actor across partitions" become routine and slow, an indexed journal earns its keep.
- **Crash windows.** Partial failure leaves a readable store by design, and drills test it. If
  recovery keeps finding intermediate states the tests didn't name, one journal append may be a
  simpler promise than several careful renames.

## Minimal evals

Optional batteries can't be a loophole, so the smallest product gets tested as a product. The
clean-environment eval is `scripts/suite10_layer_eval.py`, in standard-library Python. Every
`mb` call in it gets an allowlisted environment: an empty home and XDG tree inside its temp
root, a command path of `/usr/bin:/bin`, and no tokens, proxies, or inherited variables.
Assignment actor variables are added only to assignment commands. The network is untouched in
the sense that nothing in the walk asks for it. The eval isn't a network sandbox and doesn't
block syscalls, and this document shouldn't be read as saying it does. The eval walks the
layers in order, on the same store, because the contract is about additions rather than about
three separate installations:

1. **Core alone.** Initialize a store, create two human issues, list, close one, and show the
   other, with no assignment configuration anywhere. Three checks follow. No path named
   `assignments` exists anywhere under the temp root. No core command's output contains the
   word "assignment" in any case, which is stricter than printing no warning, since asking for
   an absent feature refusing by name is an answer, while ambient warnings are a tax. And every
   file in the finished tree is a known core store file, with nothing written outside the
   store, so the empty home collected no state. These checks read files only. "No service"
   rests on nothing having been written, because the eval doesn't look at processes, and an
   empty directory under some other name would go unseen.
2. **Core plus assignments.** Opt in on that same store, which already holds human issues,
   with `assignment init` and no scratch root. Run one disk-free dispatch through create,
   claim, evidence, deliverable, the typed finish, and close. The door must print exactly one
   generated `DONE:` line naming the assignment, and the writable-set guard must read
   not-applicable. Afterward the human issues, comments, and core configuration are
   byte-identical, which is every file except `command_history.log` (every command appends to
   it, reads included) and the new `assignments/` directory, and `list --json` means what it
   meant. Of the core commands, only `list` is compared at this layer; `show`, `create`, and
   `close` run again in the rollback step.
3. **Core plus assignments plus a writable set, with no scratch root.** The script calls this
   layer 1b. On the same root-less store, a second assignment declares a writable set and a
   byte bound and nothing else, with no allocation and no build directory, and the walk runs
   the whole door. `check-writable` must refuse an out-of-set path with exit 65, naming that
   path and no other, and accept the in-set path. The typed finish must pass the writable-set
   guard; the build-output guard may be absent or not-applicable, and the walk doesn't pin
   which. After the close, a recycle runs under the plan's hash. The plan has no entries, and
   its own `safe` verdict reads false, which the walk doesn't assert either way. The recycle
   must leave the declared output and the out-of-set file with their contents intact, and the
   record must name no recycled allocation. Nothing scratch-shaped may exist anywhere under
   the temp root (no path component named `scratch` or `allocations`, no allocation marker
   file), the assignment configuration must be unchanged, the layer-1 assignment must fold to
   the same JSON as before, and the human issues must not have moved by a byte. This is the
   walk that would find out if a writable set secretly depended on the root.
4. **Core plus assignments plus disk.** This step is larger than adding a writable set, and
   the document shouldn't claim less than the script does. It first re-runs `assignment init`
   on the same store with a scratch root. The receipt must name exactly the root it added, the
   store's creation facts must not move, an identical re-init must write nothing, and a
   different root must refuse as `scratch-root-conflict` without touching the config. The
   scratch root belongs to allocations: with none configured, the prototype records an
   allocation name but creates nothing and won't remove anything. That fact still comes from a
   probe, not from the eval. On 2026-12-24, against the debug `mb` at `633cd32`, a store
   initialized without a scratch root accepted `assignment create --allocation
   lonely-scratch`, `assignment recycle-plan` kept that allocation with the reason that no
   scratch root is configured, and nothing scratch-shaped appeared on disk. The writable-set
   half of the upgrade is walked, though. The previous step ran a writable set on the
   root-less store, and this step folds that assignment again once the root has arrived and
   requires the same JSON, so "no store migration" is demonstrated for writable sets by the
   eval. For allocations, the upgrade is one in-place config merge that rewrites no record.
   The walk doesn't cover an allocation declared before the root exists, and that is the open
   item that remains. A third assignment then declares a writable set, a build directory with
   byte bounds, and an allocation.
   `check-writable` must refuse an out-of-set path with exit 65 naming it, and accept the
   in-set path. The assignment then records a harvest, finishes with the writable-set and
   build-output guards passed, and closes. The recycle plan must be safe with exactly one
   entry, and recycling under that plan's hash must remove the allocation and the build tree.
   The record must name the recycled allocation, the journal must still hold the refused
   check, the layer-1 and layer-1b assignments must each fold to the same JSON as before, and
   the human issues must not have moved by a byte. The refusal in this walk happens at `check-writable`. The
   eval never attempts a finish with a missing or failed check, so the door's own refusal
   (exit 75) is covered by the Rust tests, for example
   `empty_writable_check_is_recorded_failed_and_the_finish_stays_shut`, and not by this eval.
5. **Rollback, exercised.** Copy the store, delete `assignments/` in the copy, and run `list`
   (equal to the earlier list), `show`, `create`, and `close` there. The copy's original
   issue and config files must still match the layer-0 snapshot byte for byte, and
   `assignments/` must not come back. That is lighter than "the core eval still passes": it
   doesn't repeat step 1's file allowlist, and the store is the eval's own synthetic one, not
   a copy of a real store. The drills script's rollback is lighter still, a `list` on a copy
   of its own synthetic store. This proves our experimental rollback works. It isn't a
   downgrade promise, and the eval's wording says so. A rollback on a copy of the real store
   is a separate drill and no part of this eval: on 2026-12-24 the assignment
   `suite10-realrollback` deleted `assignments/` from a copy of this repository's own store,
   and the exit packet records what it checked. Its human hash is the sha256 of the sorted
   per-file sha256sums of the 2,985 files under `issues/` and `comments/`, from `find
   .minibeads/issues .minibeads/comments -type f | sort | xargs sha256sum | sha256sum`, run
   from the directory that holds `.minibeads`. It reads
   `6ee6d228aa33850a108fcc8e7e9346ac94558cdd5420e99cb706559ba2cc7500` on the real store,
   as recomputed in this worktree on 2026-12-24. Whether that drill satisfies the exit
   review's rollback row below is the review's call, not this document's.

Each layer prints one PASS line, five in all. A failure names the layer and the step and
keeps the temp root, and exit 0 means all five held. The validation graph runs the walk as
`repository.minibeads.layer-eval` against the pinned `mb`, and
`py/tests/test_suite10_layer_eval.py` tests the helpers where the eval could lie: an
inherited token, a filesystem check that waves hidden state through, a failure that doesn't
name its step, a missing guard mistaken for a malformed finish record, a scratch-shaped path
on a root-less store, and a survival check that crashes on a deletion instead of failing.
Given a built `mb` in `SUITE10_LAYER_EVAL_MB`, the same file also runs the live walk and four
faulty wrappers around it (a scratch directory appears, a recycle eats the declared output, a
writable check accepts everything, a new scratch root migrates the layer-1b record), and each
must make the walk fail naming its layer and step. Without that variable those tests skip,
and a skip is no evidence. Receipt for this audit: `python3 -I scripts/suite10_layer_eval.py
--mb ext/minibeads/target/debug/mb` at `f37643efa9` plus the uncommitted layer-1b edits to
the script and its test, with `ext/minibeads` at `633cd32` (the closed-pipe fix) and a debug
binary newer than every file under `ext/minibeads/src` and `ext/minibeads/tests`, exited 0
with five PASS lines and the closing "not covered" line, on 2026-12-24.

The session manager's core eval is a different product's eval, and the layer eval doesn't
stand in for it. It is `scripts/agentctl_core_eval.py`, run in the validation graph as
`agentctl.core-eval`. It landed after this document's first version, which called that eval
owed. This slice doesn't touch the session manager, and the layer eval ends by printing that
agentctl isn't covered, so nothing here cites that eval's result as this slice's. Anyone who
needs the claim cites that eval's own run. A dogfood report that borrows credit from tests
nobody ran would poison the exit review.

The focused tests underneath the evals, `law01` through `law13` in
`ext/minibeads/src/assignments/tests.rs`, make the thirteen serialization laws falsifiable,
with injected clocks and no wall-clock budgets: stable identity in both directions, version
refusals with unknown fields surviving, a deterministic fold under shuffled and duplicated
delivery, idempotent append with spent operations refused, evidence that only grows, fenced
generations, illegal sequences as named conflicts, conflicts named while timestamps settle
nothing, offline revalidation with offline claims refused, exact round-trip including prose
that quotes our own markers, human prose untouched, re-encoding that writes nothing, and
partial failure that leaves a readable store. Beside the laws sit tests for partition refusal
and one active assignment per worker (one test covers both), the finish guards, writable-set
refusal, recycle-plan safety, and forbidden reuse keys. Semantic separation has no test of its
own: it is asserted inside the human-prose law, `law11`.

## The dogfood

This team goes first, on real new work rather than rehearsals. The prototype's own new subagents
run under assignment records in a designated prototype store — not the live registry, and not
the shared checkout's store until someone says so explicitly. Each task gets a fresh disposable
subagent, a declared writable set, a claim with its generation, a typed finish with deliverable
references, and recycling of its scratch allocation.

A running defect and improvement log keeps receipts for claim safety, recovery, offline and
conflict behaviour, coordinator attention, startup and teardown cost, disk enforcement, and
plain minibeads friction. The friction entries feed the journal question above, and the
attention entries feed D50's counters. A log written at the end from memory would keep the
dramatic failures and lose the daily tax, which is the half that decides whether a shape fits.

## The exit review

The review is defined now and run later, on evidence rather than on enthusiasm. No other team
transitions before every criterion below passes. A criterion without its evidence hasn't
passed quietly; it's open, and the review says so.

| Criterion | Evidence that would satisfy it |
|---|---|
| Recovery drills | Drill receipts for a killed holder, a crash mid-append, and outbox replay, each showing a readable store afterward, the named intermediate state, and no resent mail whose identifier was already linked |
| Conflict and offline suite | The law tests passing on the shipped code: stale, duplicate, altered, missing, and cyclic conflicts each named with a holder; offline events revalidated or conflicted; offline claims refused; timestamps settling nothing |
| Minimal-mode evals | A clean-environment run walking core alone, then assignments, then disk on the same store, with file checks showing no hidden state (files only; processes aren't inspected) and human issues byte-identical; the session manager's core eval cited only from its own run, never from this walk |
| Disk enforcement | Dogfood receipts where a real writable-set check refused an out-of-set path at `check-writable` (exit 65), and where the finish door refused a missing, stale, or failed check (exit 75), or the absence of a door refusal in dogfood stated plainly, since the Rust tests cover it and the layer eval doesn't; recycling removed real prototype allocations only after a rechecked plan; unsure data kept and reported at least once, or the absence of such a case stated plainly |
| Rollback actually exercised | A transcript of deleting the assignments directory on a copy of a real store, followed by the core eval passing and human issues reading exactly as before; the layer eval's and the drills' rollbacks run on their own synthetic stores, so they support this row without satisfying it |
| Counters against thresholds | The D50 counters with denominators and windows, hand-recorded observations included, compared line by line with the thresholds above; any crossing named with the graduation it argues for |
| Cold review of the fold and serializer | A reviewer who didn't build the slice reading the fold, the lock, and the finish door cold, with findings either fixed or carried as named open items; the review covers fenced generations, cycle admission, and crash windows specifically |

The review may conclude that low-level state belongs in an append-only journal, with minibeads
as the high-level view. That outcome needs the friction log to argue for it, and it isn't
failure — the slice exists to earn exactly that kind of answer cheaply. What the review can't do
is pass the prototype on to other teams because the demo looked tidy. The criteria above are
the difference between a shape we tried and a shape we know.

## Terms

- **Assignment.** One typed record per unit of dispatched work. It names the optional human
  task, the holder, the state, the timers, and the pointers to everything other tools own. A
  long refactor is several assignments, never one assignment that lands repeatedly.
- **Claim.** The single mutable fact: who holds an assignment now, under which generation, and
  until when. One serializer admits claims inside a partition, and expiry makes a claim
  contestable rather than free.
- **Generation.** The claim's fence, a number that only grows. Takeover raises it, and events
  admitted under a superseded generation can't move the assignment, whenever they arrive.
- **Epoch.** One run of an assignment's life. Reopening starts a new epoch over the same
  identity and the same evidence, so history doesn't get rewritten to make work look new. A
  second, genuinely different finish inside one epoch is a conflict with a holder.
- **Partition.** The configured set of work one store may claim. Dispatch refuses work owned by
  another partition by name, and work crosses as a handoff rather than as a race.
- **Deliverable.** The thing being produced, under a stable identifier that isn't a commit
  hash. Heads and evidence append to it as lineage, and revival for the same deliverable is
  the only continuity an assignment record can express.
- **Finish door.** The typed report command through which work ends, blocks, or waits. Guards
  check what they can, mark the rest unverified with holders, and keep refusals in history.
  The prose verdict line comes out of the record; it never goes in.
- **Outbox.** Durable intent that hasn't been admitted yet, including offline events. Entries
  survive until a read-back acknowledges them, replay revalidates each one, and nothing expires
  silently.

