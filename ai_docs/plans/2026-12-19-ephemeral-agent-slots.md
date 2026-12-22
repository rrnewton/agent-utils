# Ephemeral agent slots: declared outputs, then teardown

Status: living design, with three slices landed or partly landed as of
wrkslots 0.28.0 (2026-12-21). #3340 ephemeral-agent-slots is the
umbrella. #3341 slot-output-collection landed the declaration,
collection, receipt, and readiness check. The gate half of #3344
output-removal-gate landed after it, so finish and removal now enforce
a declared slot's outputs in both editions, while pinning the store
plugin in host configuration and deciding what an undeclared slot owes
teardown remain. The first slice of #3343 warm-slot-timer landed in the
same release: `wrkslots warm request|report` records a deadline the
retirement sweep honours, and pressure eviction, warm matchmaking, and
the delegation a timer needs remain. #3342 remote-worktrees-home hasn't
started. The evidence is still disposable registries against a fixture
store plugin, real finish and real removal included. Nothing uploads to
a real store, and nothing has torn a real slot down.

The owner's request, paraphrased because this tree doesn't name the
projects that consume it, is that the system should behave like
ephemeral cloud infrastructure rather than a box everyone keeps
littering. Strict disk usage (#3333 strict-agent-creation) is one part.
The job farm is the other model, since a job's outputs must be
explicitly collected and its container doesn't survive the job, while
the container image lives in a least-recently-used cache. An agent can't
run as a farm job, although its builds and validation calls can, but an
agent created here and an agent created on another machine should still
be the same operation. Provision the slot, do the work, commit the code,
send the outputs somewhere durable that isn't the working directory, and
then the slot is ready to go the moment the work hands off. Keeping it
past that point means keeping it on a strict timer as a warm cache, not
keeping it because nobody got around to deleting it.

That last distinction is the whole design. An output is something the
agent declared and the infrastructure collected, with a receipt saying
what bytes went where. Everything else in a slot is internal state, and
internal state is deletable by definition. You don't need a better
cleanup policy for it, because you never promised to keep it.

## What already exists

Most of this is built, which is why the plan is mostly about connecting
pieces rather than inventing them. I read the code rather than the guides
for each claim below, because several of these modules are contracts that
nothing calls yet, and a design that treats them as running systems would
be wrong in exactly the place it matters.

### farmd: declared outputs are live, the durable store isn't wired

A farm job declares its outputs at submit, and collection is bounded and
honest about what it didn't get.

- `SubmitBody.outputs` in `rs/farmd/src/lib.rs` holds relative paths,
  `safe_output` refuses absolute paths, `..`, control characters, and
  names the collector writes itself, and validation caps a job at 64
  outputs with no duplicates.
- `collect_outputs` in `rs/farmd/src/worker.rs` reads the work directory
  on its own thread under one deadline, because a hung filesystem can
  block a read forever. It won't follow a symlink out of the work
  directory, it checks metadata before reading so an oversized artifact
  never enters memory, and a shared cap makes declaration order the
  priority. A missing output lands in `missing_outputs` instead of
  failing the job, and collection runs after any exit code.
- `farmd collect` writes `job.json`, the log, and each artifact at its
  declared path, verifying every hash against the record.
- `rs/farmd/src/manifest.rs` carries the richer contract the live path
  doesn't use yet. `OutputDecl` adds `required`, `large`, and
  `max_bytes`, and a `ResultManifest` binds exit code to output content.
  Nothing in scheduling calls it.

Two cache stories sit beside that, and they aren't equally real. The
bundle cache in `worker.rs` is wired: a quota, unpinned entries evicted
oldest first on publish and at start, every hit rehashed whole and pinned
before the rehash, and the hit touches the entry as the LRU clock. Attempt
retention is wired too, keeping the newest 20 finished attempt
directories inside a governed worker's leftover disk. Container images
are the contract-only case. `rs/farmd/src/image_gc.rs` is a kubelet-style
collector over a dedicated cache filesystem, driven by `statvfs` with
hysteresis at 85% and 80%, least-recently-used first, never touching
pinned or in-use images, and it says plainly that no runtime adapter,
pull path, or worker pass calls it. Farmd also never pulls or prunes an
image today. So "the image is part of an LRU cache" describes where this
is going, not what a slot can lean on now.

The durable object store is in the same state, and it's the most useful
thing in this inventory. `rs/farmd/src/host_store.rs`, with its design in
`2026-12-13-farmd-host-store-plugin.md`, is a generic `HostStore` trait
plus `CommandStore`, an operator-configured process plugin. Farmd decides
what content may be stored, and a plugin on the host decides how its
store is reached. The plugin sees a SHA-256, a size, a content-derived
key, and one staging path. No job, worker, submitter, or declared path
crosses, the environment is cleared, the verb is the final argument, one
JSON request goes to stdin, one bounded JSON answer comes back, and the
deadline kills the whole process group. Verification happens on both
sides, so a receipt that echoes different content refuses. No claim,
report, collect, or CLI path calls any of it.

There's no tooling in this tree for any particular object store, and
that's deliberate rather than an oversight. The tree carries no site,
store, bucket, namespace, endpoint, or credential name, because a
reusable tool that linked one site's client would carry that site's
dependencies and names everywhere it went. A site whose store needs host
identity puts that client in its own plugin, maintained where those
details belong. This plan therefore says "the durable object store behind
the host-store plugin" throughout, and the plugin for whichever store a
host actually has lives in operator configuration outside the tree.

One more farmd piece matters for warm slots. `rs/farmd/src/checkout_target_lease.rs`
leases a checkout and its build target as one pair, because measurement
showed a persistent target under a fresh clone buys nothing: the clone
makes every source newer than the target. Nothing wires that either, but
the finding transfers directly. A slot kept warm is worth something
because its checkout's timestamps still agree with its build cache.

### wrkslots: loss is refused, but the proof stays on the machine

Wrkslots already refuses most of the loss this design worries about. What
it doesn't do is put the evidence anywhere the machine's disappearance
can't take it.

`finish` is the strongest existing piece. It accounts for every commit on
every checkout including nested linked worktrees, refuses unaccounted
commits unless you discard them by name into a verified bundle, and
judges gitignored files outside the regenerable caches. Ignored files
refuse by default. `--archive-ignored` keeps them in a verified tar under
the local salvage archive beside the registry, `--discard-ignored`
records the discard, and either way the handoff records path, size, and
hash for each file, with a manifest receipt when the set is too big to
inline. Removal then rechecks that the ignored set is still exactly what
finish recorded. `remove` also needs an owner-alive handoff, unchanged
heads, and a slot no live process is using, and `slot-blockers` reports
every one of those reasons without changing anything.

The handoff itself already lives outside the checkout. `write-handoff`
publishes a generation-bound sidecar in the control directory, and
`read-handoff` prints it and enqueues the slot for retirement.
`retire-pending` attempts a bounded group through ordinary remove, and
`finisher` plans that work, but an unattended timer can only ever produce
the dry-run report, because applying it needs the coordinator ancestry
that removal requires. A scoped delegation doesn't exist yet.

TTL is a different thing from the timer the owner asked for, and
conflating them would be a mistake. `ttl-report` and `ttl-teardown` run an
abandonment ladder off heartbeat expiry: warn at expiry, alarm after a
day, stop after two, deterministic teardown after three. Teardown rescues
first, turning uncommitted changes into a WIP commit on a dated rescue
ref or into a verified local bundle, and it refuses a live owner, a hold,
an unread handoff, and a slot still in use. That's a safety net for a slot
nobody came back for. Nothing starts a timer when a slot hands off
successfully, and nothing expires a warm slot that everyone agreed to
keep for a while.

Storage is well covered, which is what makes the remote half plausible.

- `worktreesimage.py` puts a project's whole slots tree in one sparse
  btrfs image, with a subvolume and a quota per slot, and it refuses
  slot-writing commands unless the mount verifiably is that image.
- `slotimage.py` gives one slot its own sparse ext4 image plus a state
  image for its private home, mountable by kernel loop or by FUSE.
- `reservations.py` is admission accounting over a fully allocated
  reservation image, and it refuses rather than queues.
- A per-slot build cache root derives from the slot name under a
  configured base, `<base>/<project-slug>/<slot>`, with nothing stored in
  slot state. The box binds only that slot's directory, so a lane can't
  reach a sibling's cache, and remove deletes the cache with the slot.
- `recycle` hands a dead agent's slot to a new agent while keeping its
  caches, cleaning the checkouts around them and advancing the generation.

Two gaps in this layer matter here. `create` requires source repositories
to already exist, as relative paths inside the project root or one direct
sibling, so there's no path that clones a repository a host has never
seen. And a slot directory's contents are judged exactly against its
record, so a directory for outputs inside a nested slot would be an
unexpected entry, while in flat layout it would be untracked work in the
checkout. Outputs therefore can't quietly get their own folder in the
slot without changing what a slot is allowed to contain.

### agentctl: a cloud agent gets a session, not a place to work

`start_cloud` in `rs/agentctl/src/subagents/cloud.rs` is careful about
the session and silent about the disk. It expands the profile's title,
workspace, and node templates, refuses a resume and an oversized brief,
pins the endpoint so the viewer can't watch a different orchestrator than
the one being controlled, and then runs `agentcloudctl create` with
`--workspace`, `--node-id`, `--provision`, `--envspec`, and `--purpose`
as the profile named them. The record it writes sets every slot field to
`None`. Nothing runs on the node before or after, so a cloud agent works
wherever the environment specification happened to put it, and the
workspace is a string nobody verified.

Stopping is symmetric. `stop` halts and archives the session and the
local record, and it says plainly that it doesn't release the node
reservation. Whatever the agent wrote on that node isn't mentioned,
because agentctl never knew about it.

Strict creation doesn't close this, and it doesn't pretend to. #3333
strict-agent-creation declares `strict_disk: true` in `.wrkslots.yml`,
because wrkslots owns the image, the cache root, and the isolation, and
`wrkslots strict-provision` proves a registered slot on an image mount,
creates the slot's build-cache directory, and links it in as `build-out`.
Agentctl calls that gate when it creates a lane, and only then. An
interactive start, a headless start and a trampoline child all take it,
because a headless lane takes a slot since #3328 headless-slot-box, so
headless isn't an exception and isn't refused by name. Revive, restore
and restart don't reach that start: in Rust they replay a slot a record
already holds, which means a record made before strict mode revives
unslotted, a slotted one isn't re-proved against its image mount or build
cache, and adoption, which can't even record a slot, always produces a
violation that `strict-check` reports. Python refuses its own creation
and relaunch paths in a strict workspace because it can't provision, but
that doesn't close the Rust restore path. Cloud returns before the gate,
and the detector treats cloud agents as a named false positive rather
than a violation. That's the right call for that slice, since a gate that
refuses cloud lanes without giving them a home would just block work. It
does mean strict disk usage currently describes created local lanes,
interactive and headless alike, while revive, adoption and cloud remain
exceptions with beads attached. Activation shouldn't happen until someone
decides whether a pre-strict record refuses at revive or migrates into a
slot, since refusing alone would leave a team unable to recover its lanes
after a reboot.

### The gaps, named precisely

1. Nothing declares a slot's outputs, so nothing can tell an output from
   internal state. Ignored files are the closest thing, and they're
   judged as a hazard to removal rather than as results.
2. Nothing collects a slot's results to a durable store. The ignored tar,
   the salvage bundles, and the handoff sidecar all live beside the
   registry on the same machine.
3. No receipt binds a slot generation to the bytes that left it, so a
   teardown can't ask whether collection happened, let alone whether it
   covered what's in the slot now.
4. No timer starts at handoff. TTL measures abandonment, and recycle
   keeps a cache warm only when a coordinator picks a successor by hand.
5. Removal can't be delegated to a timer, because it requires coordinator
   ancestry. `finisher` names this itself.
6. A cloud agent gets no slot, no build cache, no box, and no record of
   where it worked, and there's no home on a host for agents arriving
   from another machine.
7. `create` can't clone a repository the host doesn't have, and it needs
   a coordinator process on that host, which a visiting agent's machine
   may not have at all.
8. The image LRU, the checkout-target lease, the manifest contract, and
   the host-store plugin are all unwired, so each one is a contract to
   build on rather than a service to call.

## The lifecycle

One lifecycle covers a local lane and a remote one. If the two ever need
different answers to "where are the results," the design has failed,
because the whole point is that the machine is an implementation detail.

```text
provision -> work -> declare -> commit -> collect -> handoff -> teardown now
                                                              \-> warm timer -> teardown
```

**Provision.** The infrastructure creates a registered slot in a nested
image and a build-cache directory in the centralized build image, then
proves both the way `strict-provision` does. The agent doesn't choose
paths, and a lane that can't be given a slot doesn't start. A coordinator
may declare expected outputs here when it knows them, which is the farmd
shape, but it isn't required to, because an agent often discovers what
it's producing while it works.

**Work.** The agent writes its slot and its build cache. Builds and
validation calls may go to the farm, where they're ordinary jobs with
their own declared outputs. Nothing about this phase changes.

**Declare.** The agent, or the coordinator, names the outputs. Declarations
only ever grow: a later call adds outputs, and nothing removes one or
turns a required output optional, because a declaration you can withdraw
at teardown time isn't a promise anyone can rely on. Paths are relative to
a checkout or to the build cache, since those are the two places a slot's
work actually lands, and they're held to farmd's rules for a safe output
path. An output is one regular file. A directory of results gets archived
by whoever produced it, under a fixed name, exactly as farmd's help tells
submitters to compress a detail log rather than declaring a tree.

**Commit.** Code leaves as commits, not as stored bytes. `finish` already
accounts for every commit on every checkout and refuses the ones no remote
holds, and that accounting stays the authority. An object store holding a
tarball of a working tree would be a worse Git, and it would let a lane
hand off work nobody can review.

**Collect.** The infrastructure, not the agent, reads each declared output
and puts it in the durable store through the host-store plugin. That's the
farmd custody rule, and it matters more here, because an agent that holds
a store credential can also read other people's objects. Collection
refuses a symlinked output or a symlinked parent, refuses anything that
isn't a regular file, hashes what it read, checks the size against the
plugin's ceiling before spawning a transfer, and refuses a receipt that
echoes different content. A required output that isn't there refuses the
collection by name. An optional one that's missing is recorded as missing,
because "the agent didn't produce it" and "nobody looked" shouldn't look
alike in the receipt.

Slots diverge from farm jobs in one place here, deliberately. A job's
oversized output drops as `artifact-cap` and the job still ends, since the
alternative is losing the small provenance that explains the failure. A
slot's collection refuses instead. The slot is still there, a person or a
coordinator can shrink the output or raise the ceiling, and a partial
collection that reads as success is exactly what would let teardown delete
the part that didn't fit.

**Receipt.** Collection writes one generation-bound receipt outside the
slot, naming each declared output, its hash, its size, its content key,
and which optional outputs were missing. Content addressing makes a repeat
after a crash idempotent. The receipt is small and it's the thing a
coordinator keeps: on a remote host it has to travel home before teardown
is authorized, since a receipt that dies with the machine proves nothing.
The plugin never sees the slot, the agent, the task, or the declared path,
so store records can't become a second registry.

**Handoff.** `finish` and the handoff sidecar keep doing what they do, and
the handoff names the receipt. The interaction with ignored files is the
one place this design has to change existing behaviour rather than sit
beside it. A declared output in a checkout will almost always be an
ignored file, and finish used to refuse it, archive it locally, or record
it as discarded. None of those is right for a file that's already in a
durable store. This paragraph originally said the wiring slice should
collect declared outputs first, and that sentence was wrong about who
collects: the lifecycle above already put collection before handoff, and
finish is owner-authenticated while the store plugin holds the credential,
so a finish that collected would put that credential in the agent's
ancestry. The coordinator collects, then finish verifies. As landed in
#3344 output-removal-gate, finish rehashes the declaration and receipt
under the locks, refuses uncollected or changed state by name even under
`--archive-ignored`, records the verified result as `collected_outputs`
at schema level 4, and drops exactly the collected path, size, and hash
triples out of the ignored inventory. Undeclared ignored files keep the
rules they always had, siblings in a collapsed ignored directory included.

**Teardown, or a timer.** Once code is committed, outputs are collected,
and the handoff is read, the slot has no reason to exist. Teardown is the
default and it should happen at handoff rather than during a later cleanup
sweep. Keeping a slot is the exception, so it takes an explicit request
with a duration and a reason, and the slot expires on that timer whether or
not anyone remembers it. Warmth is a cache, and caches get evicted. The
first slice doesn't reach that last sentence yet: expiry lifts the
retirement block and a coordinator-run sweep removes the slot through
ordinary remove, because nothing may delete a slot unattended until the
delegation below exists.

Uncommitted or uncollected state refuses teardown rather than losing it.
That was already true for commits and #3344 output-removal-gate made it
true for declared outputs: a declared output with no receipt, a receipt
from an earlier generation, a receipt that doesn't cover a declaration
added since, and an output whose bytes changed after collection are all
refusals by name, at removal, in the retirement and batch sweeps, in
`ttl-teardown`, and at recycle admission. A slot that never declared
anything still keeps the existing rules, since stranding every slot that
never opted in wasn't that slice, and whether it should refuse remains
the open decision. The abandonment
ladder stays as the backstop for a slot whose owner never came back, rescue
included, because a timer that deletes unrescued work would be worse than
the clutter it removes.

## A home for agents that arrive from another machine

Every host that accepts visiting agents gets one top-level directory for
them, `~/remote-worktrees/` by default, and everything a visitor writes
goes inside it. The point isn't tidiness for its own sake. We're a guest on
that machine, it may have no team of ours running on it, and a person who's
never heard of this system should be able to see what we put there, how big
it is, and what happens if they delete it.

```text
~/remote-worktrees/
  README.md                  what this is, who owns it, how it cleans itself up
  registry/                  the wrkslots control directory, outside every image
  repos/<name>/              source repositories, cloned once and shared by slots
  images/worktrees.img       the one btrfs image holding every visitor slot
  images/build.img           the centralized build image, one directory per slot
  slots/<slot>/              slot subvolumes, mounted from the worktrees image
```

The registry stays outside the images, as the worktrees image already
insists, so an unmounted or corrupt image can still be diagnosed. Source
repositories get their own directory because they're a growing collection
that shouldn't share a directory with configuration, and so do the slots.
One image holds every slot and one holds every build cache, which is the
centralized build image principle applied to a host that has no project of
its own to centralize around.

Provisioning on a host with nothing of ours on it goes in this order:

1. Create the home and its configuration, with quotas sized to what the
   host can spare. Admission refuses when the budget is spent, exactly as
   the reservation image does, because a guest that fills someone else's
   disk is the failure this whole design exists to prevent.
2. Clone each repository the slot needs into `repos/`, if it isn't there
   already. This is the piece `create` can't do today. The clone comes
   from a URL the infrastructure names, never one the agent supplies, it's
   a plain clone of the remote's refs rather than a copy of anyone's
   working tree, and a second visitor reuses it through linked worktrees
   instead of cloning again. Repositories are a cache too, so they're
   evictable when no slot references them and the home is over budget.
3. Create the slot and its build-cache directory with the same wrkslots
   commands a local lane gets, then prove both.
4. Start the agent in the slot, boxed the same way, and record the slot in
   the agent's record on the machine that asked for it.

Step 3 has a dependency worth naming. `create` needs a live coordinator
process, and a visiting host may have none. The spawn trampoline (#3334
spawn-trampoline) is the shape that fixes it: a host-side infrastructure
process that takes bounded requests, records parentage itself, and enforces
caps, so the caller never gets registry writes. On a remote host that
process is also what owns collection, since it's the thing holding the
store plugin, and it's what runs the warm timer after the agent's session
ends. Without it, remote provisioning would mean handing a visiting agent
the keys to the registry, which is the opposite of playing nicely.

Collection and teardown then run the same lifecycle as a local slot, with
one addition. The receipt and the handoff travel back to the requesting
coordinator before teardown is authorized, and the coordinator records them
where its own registry lives. A node that disappears after that point loses
nothing, which is the property an on-demand machine already forces on us
and a borrowed devserver should have as well.

An agent working on a monorepo checkout that no Git slot can hold keeps that
checkout, and this plan doesn't try to replace it. The lifecycle still
applies to its results. Code leaves as a published change, outputs get
declared and collected, and the checkout itself is internal state that the
host may reclaim. Eden slots are the middle case and they're mostly built,
including mounts inside the worktrees image, so a visiting Eden lane is a
provisioning question rather than a design question.

## Local and remote creation are one operation

The test I'd hold this to is simple. Given the same request, the only
difference between creating an agent here and creating one elsewhere should
be which host's infrastructure process answers.

| | Local lane | Visiting lane |
|---|---|---|
| Slot | project image, registered | remote image, registered |
| Build cache | centralized build image | centralized build image |
| Source | repository already present | cloned into `repos/` if absent |
| Box | wrkslots box, strict gate | same box, same gate |
| Code out | commits `finish` accounts for | commits `finish` accounts for |
| Outputs out | host-store plugin, receipt | same plugin contract, receipt home |
| End | teardown, or a warm timer | teardown, or a warm timer |

Two things have to change in agentctl for that table to be true. A cloud
profile has to name a slot request rather than a workspace string, so the
workspace becomes something the infrastructure derived and proved instead
of something a profile asserted. And the strict gate has to stop exempting
cloud, which it can only do once a cloud lane has somewhere to go. Both
belong to #3342, and the harness support matrix needs its cells updated in
that same change.

## The warm timer

A slot kept past handoff is a cache entry, and it should be managed like
the ones farmd already manages. The request names a duration and a reason,
the record carries the deadline, and the slot goes when the deadline passes.
Renewing takes another explicit request, because a cache that renews itself
on every read is a leak with a justification attached.

The first slice of #3343 warm-slot-timer landed that request, that record,
and that renewal, and it stopped there on purpose. `wrkslots warm request`
needs a duration and a reason with no default, caps a request at a week as a
bound rather than a measured policy, and accepts only a slot that already is
a cache entry: a finish handoff, declared outputs collected and current, no
hold, a matching retirement-queued handoff read, and no blocker beyond live
processes. The generation-bound sidecar lives under `control/warm/`, and one
blocked reason in the retirement derivation keeps the slot out of the queue's
attempts, `retire-pending`, and the finisher, with Rust's queue reading the
same record in the same words, holds keeping precedence, and `ttl-teardown`
refusing a warm slot by name. Past the deadline the block simply lifts and
ordinary remove does the work, so no new deletion code exists to keep honest.
`warm report` rechecks every record and classifies it warm, expired-ready,
expired-blocked, invalidated, unreadable, or stale, expired first and
least-recently-used leading, without inventing a pressure threshold nobody
configured. A direct remove can still evict the cache on purpose. Everything
below this paragraph is still design.

Pressure beats the timer. A slot inside its window can still be evicted
when the image is over its high threshold, least-recently-used first, which
is the image collector's policy applied to slots rather than container
images. Nothing has to be rescued at that point, and that's the freedom
collection buys: the code is on a remote, the outputs are in a store, and
the only thing in the slot is warmth. Eviction still rechecks the receipt
and the checkout before deleting, since a slot someone wrote into after
handoff isn't a cache entry anymore and should refuse by name.

Recycle is how a warm slot gets used, and it already keeps caches while
cleaning checkouts and advancing the generation. What's missing is the
matchmaking: a new slot request for the same repository and a nearby base
should be offered a warm slot before a cold one, and the receipt should say
whether the lane started warm. Warmth decays with distance from the base
commit, so a slot that's weeks behind isn't worth much, and the checkout
lease work is the warning label here. A target without its checkout, or a
checkout rewritten by a forced checkout, isn't a smaller version of the
benefit. It's the rejected one.

None of this runs without a delegation that doesn't exist. Removal requires
coordinator ancestry, so a timer can plan retirement and can't perform it.
The trampoline is again the answer, since a host-side process that already
owns provisioning and collection can own expiry too, with its authority
scoped to slots whose receipt and handoff it can prove.

## The first slice, and why it's this one

#3341 slot-output-collection added `wrkslots outputs declare|collect|check`,
and I picked it over a remote provisioning dry run because outputs are the
load-bearing half.
Remote provisioning without collection just litters someone else's machine
more neatly, while collection is useful locally on the day it lands and it's
the piece every later slice needs a receipt from.

The slice is deliberately narrow:

- Declarations and receipts live in `control/outputs/<machine>/<slot>/`,
  one file per generation, outside the slot and outside the registry rows.
  No schema change, no event log entry, and no Rust replay to keep in step,
  which is what makes this safe to land while the editions are mid-cutover.
- Collection speaks the existing host-store plugin protocol, so the plugin
  a host writes for its store serves farm jobs and slots alike. Wrkslots
  becomes a second authorized issuer of upload manifests, with the
  declaration as its proof, which is the same relationship cache custody
  already has between the two tools.
- `check` reports output readiness beside the blockers remove would raise,
  and it says which is which. It wasn't a new `slot-blockers` entry at first,
  because that command promises every reason remove would refuse and remove
  didn't enforce outputs yet. Claiming a blocker that removal didn't honour
  would have been worse than admitting the gap. The gate slice closed that
  gap, so `slot-blockers` carries the same kinds now.
- The plugin comes from an explicit argument, so the caller is the
  coordinator or the infrastructure and a receipt is only as trustworthy as
  whoever collected it. Pinning the plugin in host configuration belongs
  with the wiring slice, since host-specific values belong in the untracked
  local override and that override accepts a fixed set of keys.

Tests run in a disposable registry with a real Git remote, a slot, and a
fixture plugin that stores objects in a temporary directory and implements
the protocol honestly, hashes included. They cover declaration rules,
symlink and traversal refusals, missing required and optional outputs, a
lying plugin, a changed output after collection, a declaration added after
collection, an earlier generation's receipt, uncommitted work, and a slot
that's genuinely ready. No test reaches a real store, a live registry, or a
real slot.

What it doesn't prove is worth saying out loud, and the slices since haven't
changed that part. A fixture plugin isn't a store, so latency, credential
expiry, and a real ceiling are all unmeasured. The gate is wired into finish
and removal now, with a real finish, a changed-output refusal, recollection,
real removal in both editions, and a Python-finished slot removed through
Rust in the disposable evidence, but no real store, slot, or teardown has
been touched. And no remote host has been touched either.

## Order of work

1. #3341 slot-output-collection: declaration, collection, receipt, and the
   readiness check. Landed with this plan and closed; a real store stays
   unverified.
2. #3344 output-removal-gate: the gate landed in wrkslots 0.28.0, and the
   issue stays open for what's left. The coordinator collects and finish
   verifies and records `collected_outputs` at schema level 4, removal reads
   the declaration and receipt itself before salvage and again before the
   fence, and `slot-blockers`, `retire-pending`, the removal batch probe,
   `ttl-teardown`, and recycle admission honour the same gate in the editions
   that have each command, with one refusal body. What remains is the plugin
   moving from an explicit collect argument into host configuration, where
   the untracked local override accepts a fixed set of keys, and the
   deliberate decision about undeclared slots, which keep the existing rules
   for now. A declared output inside an initialized submodule and Eden's own
   dirty rules are the named edges of the landed partition.
3. #3343 warm-slot-timer: the deadline slice landed in the same release, and
   the issue stays open. A request needs a duration and a reason with no
   default, the sweep honours the generation-bound record in both editions'
   queues, expiry lifts the block for ordinary remove, and the report
   rechecks every record. Eviction under pressure, warm matchmaking through
   recycle, and the delegation a timer needs remain, and that delegation is
   #3334 spawn-trampoline's to provide. Direct remove stays ungated by
   warmth, and `--coordinator-authorized` is still self-asserted.
4. #3342 remote-worktrees-home: the home, fresh clones, the host-side
   process, and a cloud profile that requests a slot. It depends on #3334
   spawn-trampoline for authority and on #3344 output-removal-gate for a
   teardown that can be trusted, and it removes the cloud exemption from the
   strict gate.

Headless lanes no longer sit across all four, because a headless lane
takes a slot since #3328 headless-slot-box and a strict start gives it one,
so it has outputs to declare like a pane does. The lanes with no
outputs to declare are the ones strict creation never judged -- a
pre-strict record revived unslotted, an adopted pane, a cloud lane -- and
this design inherits that gap rather than working around it.

## Open questions

- How long may a warm slot live by default, and who may ask for longer? A
  day feels right for a cache and wrong for a lane someone means to resume
  after a weekend, and I'd rather measure recycle hit rates than guess. The
  landed slice didn't answer this: it requires a duration, caps it at a week
  as a bound, and makes requests and renewals countable, which is the
  measurement's raw material rather than the measurement.
- Should an undeclared slot eventually refuse teardown? The gate covers a
  slot that declared outputs, `--none` included, and leaves every slot that
  never opted in under the existing rules, while `outputs check` still calls
  it not ready and a warm request refuses it. Closing that gap is a migration
  with a date attached, not a stricter reading of the landed code, so it wants
  a deliberate decision about the slots already standing.
- Should a validation slot declare outputs too? Its evidence already lives
  outside it by construction, so the honest answer may be that validation
  slots are exempt by name, but that's a decision for whoever owns the
  evidence directory.
- Where does a remote host's store credential come from, and what may a
  visiting host's plugin read? Collection only needs put, which is a good
  reason to give it nothing else.
- What's the retention policy for stored outputs? The host-store contract
  deliberately has no delete, so expiry belongs to the store or to a later
  garbage-collection slice, and a receipt that outlives its objects should
  say so rather than 404 quietly.
