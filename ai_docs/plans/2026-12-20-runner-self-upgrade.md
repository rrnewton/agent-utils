# Runner self-upgrade: survey and dark core

Design and first slice for #3102 runner-self-upgrade, an owner P0.
[galaxy-preview] Written 2026-12-20 against `origin/main` `53ea063749`.
The slice is dark in the strict sense: a new library crate
(`rs/runner-upgrade/`) that nothing depends on, no release source, no
signing key, no adapter for any runner, and no live process touched.
Its tests are written and unrun; they go to the farm before anyone
calls the core proved.

The one-sentence version: the tree already knows how to stage
immutable snapshots, flip a link atomically, and roll back a service
that doesn't prove healthy, but it has no signed release, no target
triple in any deployed binary, no download path for its own artifacts,
and only one runner with a real upgrade drain. So this slice builds the
trust half and the transaction, surveys every runner for the move
that's safe for it, and refuses most of them by name until their
blockers land.

## What exists, and what doesn't

Four pieces of machinery were worth copying rather than reinventing.

Agentctl's services snapshots stage under a dot name, seal binaries
`0500` and records `0400`, rename into `snapshots/<commit12>/` under a
per-commit lock, and prove a reused snapshot by rehashing every file
(`rs/agentctl/src/services/snapshot.rs:1`, `:152`, `:581`).
`swap_link()` moves one unit's link by renaming a new link over the old
and syncing the parent (`rs/agentctl/src/services/refresh.rs:2362`), and
refresh preflights health, requires a soak with a stable process
identity, and health-checks the old service again after a rollback
(`refresh.rs:748`, `:932`, `:2127`). Farmd's manifest module hashes a
canonical binary encoding — domain separator, length-prefixed strings,
fixed-width integers, one fixed order — precisely so serializer choices
can't move a cache key (`rs/farmd/src/manifest.rs:210`). And
merge-queue's `drain-for-upgrade` is the drain contract to generalise:
one request file naming the daemon's pid, honoured only by that daemon,
cleared by a successor at startup, finishing in-flight validations and
acting on their verdicts before it exits (`rs/merge-queue/src/drain.rs:1`,
`run.rs:1714`).

The absences are just as definite, and each one was checked by searching
the committed tree rather than assumed:

- **No signature on any release.** Ed25519 exists for the farm server's
  identity, relay envelopes and registration keys, all with good habits
  worth reusing (`verify_strict`, weak-point refusal, pinned 64-hex
  keys). `snapshot.json` records schema, commit, build time, source and
  per-file hashes, and nothing else — no key, no triple, no version, no
  sequence (`snapshot.rs:620`). The portal serves a binary with a hash
  header computed from the same file on the same channel, which proves
  the transfer arrived intact and nothing about who built it.
- **No target triple at runtime.** Build-time code asks the compiler,
  and one workflow builds a single static target, but a deployed binary
  can't say which triple it is. The installers don't check architecture
  either; a wrong-architecture binary surfaces at its smoke test.
- **No download of our own binaries in Rust.** The one complete download
  path provisions a third-party runtime with a checksum pinned in the
  script. Most crates have no TLS stack at all.
- **No listener handoff anywhere.** No socket activation, no inherited
  descriptors, no `SO_REUSEPORT`, no readiness units. Every listener is
  bound by the process that serves it.
- **No floor.** Turnover refuses a candidate that doesn't descend from
  what's running, but plain refresh doesn't, and nothing remembers a
  release that failed its soak. A bad candidate can be retried by every
  timer, forever.
- **No state compatibility check.** A candidate that migrates state and
  then fails health hands the old binary data it may not read. Rollback
  material covers definitions and helpers, never data.

One habit had to break deliberately. The snapshot builder asks a freshly
built binary for its commit before it records the hashes, and reuse
probing does the same. A binary this host just compiled from a named
commit is a different trust story from bytes that arrived over a
channel, so the core executes nothing the source sent — no version
probe, no plugin check — until the signature, the policy and every
digest have passed.

## The runner survey

I judged each runner by the move that's safe for it. **Drain** means
stop taking work and finish what's running. **Handoff** means the
candidate takes the listening socket. **Restart** means a plain restart
loses only caches or durable-and-replayed state. **Between runs** means
nothing is standing, so an atomic swap is the whole job, provided nobody
signals the invocation already in progress. **Refuse** means the move
itself isn't safe yet. Unrecognized runners refuse too, which is the
fail-closed lesson from the team-pin census: ordinary discovery silently
skips units it can't classify and then reports success over a population
it never saw (`rs/agentctl/src/services/discover.rs:340`,
`pinned.rs:1263`).

### The farm

The documented unit of upgrade is still the whole farm, drained by veto
and restarted on one commit, and the code earns that caution.

| Runner | Judgement | Why |
|---|---|---|
| Queue server | Refuse | Nearly stateless between connections with singleton locks and durable records, but no signal handler, accept-stop, connection drain or maintenance verb. A short same-wire restart inside a lease probably lets attempts continue; nobody has proved it. |
| Pull worker | Refuse | The veto drains claims, but startup reaps a predecessor's jobs instead of adopting them. The ungoverned path has no singleton lock and doesn't even ask whether the predecessor is alive (`host_custody.rs:366`); the governed one refuses a live predecessor and kills only a dead one's attempts. |
| Governor | Refuse | Not a process. It's a thread inside the worker holding the cgroup scope, declarations and ramp state, and a restart starts at the floor. |
| Host launcher | Refuse | The veto plus capacity staleness can quiesce it, but it adopts no wrapper, claim or custody, and a crash leaves the node refusing work until a person proves containers gone. |
| Launch client, wrapper, job helpers | Never separately | One attempt each. Workers resolve helpers per attempt, so the old version must stay addressable until the process exits. |
| Coordinator clients | Refuse | No daemon, but reads reconcile and resubmit, and a long-lived `wait` keeps doing so under an old binary. State needs a writer-build gate first. |
| Portal, tunnel, dashboard | Refuse | The portal has no request drain and serves the binaries an upgrade replaces. The tunnel is part of the worker's lease story. A dashboard restart mints a new token and, by default, a new port. |
| Tray, Windows client | Refuse | Neither exists. The tray is a typed state and a `--once` printer (`tray.rs:7`), the crate is Unix throughout, and the Windows installer puts the worker in a Linux environment, so there's no Windows worker either. |
| Static one-shots, capacity cron | Between runs | Bounded calls that own nothing; the cron already fails closed on stale snapshots. |

Two details decide the install layout on their own. Workers resolve
their own executable for every attempt's helper, and scheduler containers
bind-mount a configured binary path read-only. Replacing a mutable file
therefore mixes new helper code under an old supervisor or leaves running
containers on an old inode. Versioned directories, with units pointing at
a version, turn both into non-events. The merge-queue drain sequence
can't be copied as written for the same reason: "replace the binary
first, then drain" is safe only where the running process keeps the file
it started from.

### Agentctl services and the unrecognized

Discovery knows five kinds and no catch-all. The bridge, both watchers
and restore have workable moves; the rest of the population is the
finding.

| Runner | Judgement | Why |
|---|---|---|
| Chat bridge | Restart | Durable cursors, leases and a delivery ledger make a fresh process resume rather than duplicate. There's no pass-boundary drain, and snapshots carry one chat provider only. Health is the strongest in the tree: exact pid, plugin home, and an event younger than the restart. |
| Watch-agents, watch | Restart | Episode memory and alert state persist per pass, so a restart won't report one episode twice. An interrupted repair heals on the next pass rather than resuming. |
| Headless wrapper | Refuse | Refresh waits for the wrapper to report idle, but nothing fences a new turn out between that answer and the restart. It wants a quiesce verb on the control socket, plus health that names the harness child. |
| Restore, restore-teams | Between runs | Boot oneshots. The active case needs an explicit refusal while the restore lock is held, since `activating` currently counts as inactive. |
| Recovery supervisor, team driver, inbox watch | Refuse | Detached or timer-armed processes with no unit to restart and no health file a supervisor knows about. Armed timers also capture the binary and argv when they're set. |
| Chat launch, MCP, tail, console | Owned by a parent | These belong to whoever spawned them. Replace them when the parent respawns, and say so. |
| Chat plugins, warm worker | Refuse | Children of a supervisor. Handing the bridge a new manifest and letting its Close-then-restart path work is the upgrade; replacing a plugin under it isn't. |
| Anything else in a unit file | Refuse | Script-wrapped commands, unknown subcommands, several `ExecStart`s and relative registries are all invisible to at least one census today. Unknown means unmoved until a person names it. |

### The chat server, and why handoff isn't its first move

Vibe-talk is where listener handoff would pay most, and it's also where
overlap is least safe. One Tokio listener binds late in startup with no
socket options (`vibe-talk/src/main.rs:1330`). Behind it stand two SQLite
files, an exclusive message-cache lock held for the process's life, live
fan-out with in-memory replay tails, per-destination post lanes,
single-use voice tickets and an event-tail child with an atomic cursor.
Shutdown gives connections five seconds, which cuts server-sent events
into a `reset` on reconnect and ends a voice call outright, because the
relay pumps frames in a task no shutdown path tracks.

`SO_REUSEPORT` is the wrong tool here. A second process that finds the
cache lock held degrades to cacheless and keeps serving
(`vibe-talk/src/cache/lifecycle.rs:540`), so the kernel would spread
connections across a ready process and a cacheless one, while both
double-poll providers and split the lanes that exist to serialise sends.
What would work is a listening socket held outside both processes: the
old one drains and exits, the new one opens state and accepts from the
same socket, and the backlog queues new connections in between. Existing
connections still die, so that buys "no refused connects", not "no
interruption".

The core therefore keeps an explicit handoff state and gives it to nobody
yet. Vibe-talk refuses until it has a drain verb, a deferral while a
voice call is open, an upgrade candidate that refuses a held cache lock
instead of degrading, and a state contract — its migration ladder already
refuses a file newer than the binary knows, so a ladder step could
silently make rollback impossible. If a proving ground is wanted, a
stateless static server proves the socket mechanics and almost nothing
about this one, where the socket isn't the hard part.

### Everything else

Most of the population isn't daemons at all, which is the good news and
should shape where the complexity goes. Swap-only is the default; drains
are the exception.

| Runner | Judgement | Why |
|---|---|---|
| Merge-queue serve | Drain | The one real upgrade drain, with a heartbeat a supervisor can judge. It still doesn't report its own build. |
| Merge-queue donors | Refuse | A cap of zero stops claims, but the donor stays alive on purpose, and revision matching makes queue and donors one fleet in practice. |
| Tick-hub | Between runs | One tick per invocation under a timer. The cleanest case in the tree. |
| Dagrun, gate admission | Between runs, never signalled | No resume; a signal tears the cgroup scope down. New invocations replace old ones within a cycle, and a running gate is a reason to wait rather than force anything. |
| Local CI hub | Refuse | Its Rust read core looks one-shot, but the primary edition is a long-lived Python runner with no drain verb or heartbeat. Detached per-run supervisors must never be touched either. |
| Agent-usage poller, link pinger, static servers | Restart | History on disk, idempotent polls, no state behind the socket. The first two would be better as timers, which deletes their upgrade problem. |
| Agent-teams, gh-paced, herdr-run, wrkslotsd, wrkviz | Between runs | One-shots with locked, durable state. Exactly-once ledgers and per-run spools make a swap mid-traffic safe, given nobody kills a sleeping wrapper or an orphaned pane command. |
| Python runners generally | Refuse | The "binary" is an interpreter, a mutable checkout and installed dependencies. Pinning all three together is a different transaction from a version directory, and gate, wrkslots, the experiment runner and the speech sidecar all sit here. |
| Short one-shots | Between runs | Directory sizing, change classification and the landing planner own nothing worth protecting. |

Two consequences cut across the table. First, almost nothing reports its
build: workers don't advertise a version, heartbeats and health bodies
lack a commit, and the chat plugins don't carry build-stamp at all. An
upgrader that can't see which build is serving is guessing about both
eligibility and success, so build identity in every health surface is
prerequisite work, not polish. Second, "refuse while busy" is a
first-class outcome with a retry. A voice call, a running gate and a donor
validation are reasons to wait an hour.

## The transaction

The core's order is the design, so it stands in one function a reviewer
can read top to bottom.

1. **Judge the runner first.** A refused or unrecognized runner stops
   before the source is asked anything, so wiring a source to a worker
   can't quietly enable it.
2. **Fetch the signed manifest** from an authenticated source, parse it
   strictly, and check its shape.
3. **Verify the signature, then everything local:** runner, target
   triple, exact wire, state schema, the floor, ancestry where something
   can judge it, and the total size. No file has been fetched yet.
4. **Stage every file** under a staging name, hashing and counting as
   bytes arrive and cutting a transfer off the moment a file outgrows its
   signed size. Fsync each file, seal it read-only, store the exact signed
   manifest bytes, then rename the directory into `versions/` and sync
   the parent. A version directory that already stands gets proved and
   reused, or refused; it never gets written into.
5. **Preflight the running version's health.** A fault that was already
   there shouldn't be blamed on the candidate.
6. **Move the runner** by its mode: drain, hand the listener off, or
   nothing at all for a restart or a between-runs swap. Each step is a
   journaled state before the engine takes it.
7. **Flip the pointer** in one atomic move, advance the floor, restart
   unless the candidate already holds the listener, and block on the
   runner's real health signal.
8. **Settle it.** Healthy records completion first and only then deletes
   the old version, so a crash mid-cleanup can't leave recovery trying to
   roll back to a directory that's gone. Unhealthy flips back, restarts
   the old version at its untouched directory, and proves it healthy too,
   or keeps the journal and says the state wants a person.

Recovery at startup reads the pointer to learn which side of the flip a
crash landed on. A candidate nobody proved healthy doesn't keep the job
just because the process that doubted it died.

## The signed manifest and its source

A manifest names its runner, target triple, full commit, semantic
version, monotonic release sequence, exact wire where one exists, the
state schema it writes, its entrypoint, and every file's relative path,
SHA-256, exact size and executable bit. Binding the runner and the triple
into the signature stops a release signed for one daemon, or one machine
shape, from being replayed at another. Paths that could land outside the
version directory refuse in the verifier rather than at write time,
Windows separators included, so every platform judges one manifest the
same way.

The manifest travels as strict JSON, because a person should be able to
read what a release claims. The signature covers the canonical encoding
built from the parsed fields instead, following farmd's precedent, so key
order and whitespace can't change what was signed and no field can borrow
bytes from its neighbour. Release tooling and the verifier share that one
function.

There is no unauthenticated fetch to warn people away from, because the
crate ships no fetcher. A source must present a peer it authenticated by
verifying a fresh challenge signature under a pinned key, and the proof
value has private fields, so holding it is the proof. The release
signature is still the root of trust — an authenticated source that lies
can't forge a manifest — but an unauthenticated one could waste disk,
learn which runners exist, and hold an old signed manifest in front of a
runner that would otherwise move on. A challenge authenticates a peer
without binding the channel, exactly as farmd's server authentication
notes about its own, so a network transport still owes SSH, TLS or
something with the same job.

Release keys are their own keyring, and the engine refuses a configuration
where the transport peer holds one. A farm server's identity says "this
farm is the farm you pinned"; it doesn't say "these bytes are a release",
and conflating them would let a compromised channel become code execution.
Rotation is two active keys for a while, with the old one pinned until
every runner has moved. Revocation is a name judged before the signature,
so a revoked key's perfectly valid signature still refuses.

### No downgrade, stated honestly

Commit hashes don't order themselves, and a bare binary carries no
repository to ask. Semantic versions don't carry the decision either,
since exemptions let two builds share a version and a side branch can
carry a higher patch number than main. Build-stamp is a cross-check rather
than an authority: hash-binding proves a stamp describes these bytes, not
who wrote either, and unstamped or dirty are both honest states.

So the signer assigns a monotonic sequence per runner, across every
target, and the store remembers the highest sequence whose pointer flip
ever happened. Nothing at or below that floor installs again, including
the release that just failed its health gate and anything older a source
offers after a rollback. What that trusts should be said plainly: the
signer never issues a sequence twice, never goes backwards, and only
signs successors. The core can't prove any of it. What it can do is accept
an ancestry answer where something local really knows — a runner carrying
a repository, or able to ask one it trusts — and refuse a proved side
branch however high its sequence. Where nothing can judge, the answer is
`Unknown` and the outcome says the sequence decided alone, rather than
letting a report imply a proof nobody made.

Two costs follow, and they're choices rather than accidents. A transient
health failure still burns the sequence, so the fix is a new release with
a new number rather than a retry. And deleting the old version after a
proved-healthy candidate, under a floor that won't go backwards, means
there's no rollback past the health gate at all — only fix-forward. That's
why the health signal has to be a real one with a soak in it, and why
retention is an operator decision below rather than a default I picked
quietly.

### The wire is exact, and exact isn't enough

`farmd/wire/v4` compatibility is string equality in four places with no
negotiation or capability set, and the signed handshake binds the schema
itself (`rs/farmd/src/lib.rs:97`, `:1963`). The core mirrors that: a runner
whose peers require a wire refuses a release naming any other, or none,
because a wire bump is a coordinated fleet upgrade rather than a
self-upgrade.

Matching the string doesn't make two commits interoperate, though. Nearly
every wire and record struct refuses unknown fields, so a newer worker
serializing a field an older same-wire server doesn't know fails claim
parsing against it. Durable records are stricter still, and the wire
comment already says rollback past a newer record needs the pre-upgrade
state copy. The core's wire check is therefore necessary and nowhere near
sufficient: fleet activation needs exact-build agreement, tolerant
additive fields, or a tested compatibility matrix, and that's the farm's
decision to make before any farm runner leaves the refused column. A wire
mismatch should also produce a named version refusal on both sides instead
of today's malformed-proof error.

State gets the same treatment in miniature. The manifest names the schema
the candidate writes, and a change refuses unless local policy says an
adapter makes it survivable — a proved backup before the flip and a
restore on rollback, or a schema the old binary provably still reads. The
engine can't check that claim, so setting it is the adapter's reviewable
promise.

## The store, Windows included

```text
ROOT/
  state.json                 floor, current release, journal, deferred cleanup
  current -> versions/7-…    the pointer
  versions/
    6-0123456789ab/          one release, read-only, never edited in place
      manifest.json          the exact signed bytes it was staged from
      bin/…
    7-…
```

Versions get their own directory because they grow with use, and a
candidate always stages under a name no running process is executing
from. That one rule is most of the Windows story. Links there need
privileges a runner shouldn't ask for, so the pointer is a regular file
naming the current directory, replaced atomically. A running executable
is locked, so the upgrade flips the pointer, restarts, and leaves deleting
the old directory to the next start, when nothing holds it open.
`retry_pending_cleanup()` at startup is the whole mechanism, and on Unix
it collects whatever a crash left queued. Windows doesn't offer a
directory fsync through the standard library, so there the file syncs and
the atomic rename are what the code can promise, and it says so in a
comment rather than pretending otherwise.

Nothing Windows-side can be proved in this slice, because no client exists
to prove it with. The test exercises the pointer-file layout rather than
the platform, which covers the transaction shape and not real file
locking, antivirus interference, or whatever a future tray's supervisor
turns out to be.

## What this slice contains

`rs/runner-upgrade/` is a new library crate rather than a module in an
existing one. Build-stamp was the candidate, since provenance and upgrade
are neighbouring questions, but it would've pulled signature verification
into thirteen tools and bumped every one of them for a dark feature.
Farmd already carries the dependencies, and putting the core there would
make every other runner depend on the farm to upgrade itself. A library
with no consumers keeps the direction honest, and it isn't a tool, so it
has an independent crate version and no changelog of its own.

The crate's build script compiles the target triple in from Cargo's own
`TARGET`, since the standard library doesn't expose it and a deployed
binary can't assume a compiler is present. Its tests judge what actually
happened — which processes a supervisor was asked to run, what the pointer
names, which directories still stand — because a refusal that claims to be
pre-execution has to leave the supervisor's event list empty, or it isn't
one. Covered: tampered bytes at the same length, a manifest rewritten
after signing, a revoked key, the wrong triple, a higher semantic version
at a lower sequence, a proved side branch, a mixed or missing wire, the
worker and launcher refusing before the source is even asked, an unhealthy
candidate rolling back to an untouched old version and then refusing its
own retry, the old version standing through the health check and going
only after it, the pointer-file layout with deferred cleanup, recovery
after a flip nobody proved, and a handoff candidate that isn't restarted
out of its own handoff.

Those tests haven't run. The host wasn't to take local Cargo work for this
slice, so the farm owes the first compile, clippy pass and test run, and
the validation graph already has the crate's node waiting for them.

## The order I'd build the rest in

1. **Release tooling and a source, dark.** Build per target from a clean
   archive, sign the manifest, publish artifacts into a content-addressed
   store — the farm's CAS and the launcher's hash-named snapshots both show
   the shape — and prove a runner can stage and verify a release it never
   activates. Nothing else is worth doing until staging is boring.
2. **Build identity everywhere.** Every health surface, advertisement and
   heartbeat names its version, commit and triple. Without it the rest is
   guesswork, and it's useful on its own.
3. **One between-runs runner end to end.** A timer one-shot exercises the
   whole trust path with no drain, no health ambiguity and no outage when
   it's wrong.
4. **Merge-queue serve.** It already has the drain and the heartbeat, so
   its adapter is mostly translation, plus the donor fleet question.
5. **The agentctl kinds that restart well,** reusing services' health
   proofs rather than writing second ones, and extending snapshots to both
   chat providers.
6. **The blockers, in their own issues.** A singleton lock for the
   ungoverned worker before anything farm-side; adoption or a proved
   drain-and-exit for worker and launcher; a quiesce verb for headless; a
   drain verb, voice deferral and cache-lock refusal for the chat server;
   a census that sees script-wrapped, timer-armed, detached and
   interpreted runners and fails closed on the rest.

## Decisions only the operator can make

- **Who holds the release key, and where.** Offline, on a build host, or
  in a service? Everything else in this design is downstream of that
  answer, including whether a compromised build machine can sign.
- **One signer, or a threshold?** The keyring takes several active keys
  with any one sufficient. Requiring two signatures is a different
  manifest, and it's cheaper to decide before anything signs.
- **Rotation and revocation distribution.** A revocation can't travel only
  over the channel it's revoking trust in. Runners need a way to learn one
  that doesn't depend on the source being honest, and a runner that's been
  offline through a rotation needs a stated path back.
- **Sequence assignment.** Who or what issues sequences per runner, and
  what stops two build machines from issuing the same one? The floor's
  whole value rests on this.
- **Retention.** Delete the old version once the candidate proves healthy,
  as this slice does, or keep one previous version and a manual rollback
  that the floor would otherwise forbid? Keeping it means deciding who may
  lower a floor, and how that's recorded.
- **Channels and cadence.** Does every runner track main, or are there
  rings? How long does a release soak on one machine before the rest take
  it, and who can halt a rollout?
- **Fleet activation for the farm.** Exact-build agreement, additive-field
  tolerance, or a compatibility matrix — and whether dark staging plus a
  drained cutover is acceptable indefinitely.
- **What health means, per runner.** A completed pass, a serving listener,
  a claimed job? The soak length is the only thing standing between a
  latent bug and fix-forward, so it shouldn't be picked by whoever writes
  each adapter.
- **Python runners.** Pin interpreter, code and dependencies as one
  artifact, convert the pollers to timers, or leave them to the checkout?
  They're refused here, and refused isn't a plan.
- **Who runs the upgrade.** The runner itself, or a small stable supervisor
  that upgrades rarely and can be trusted to recover? Self-hosting means a
  new binary may have to recover its own bad transaction, which the journal
  supports and I'd still rather not lean on.

## Not in scope

No live runner changes behaviour, no standing process gets touched, and no
release gets published. The core doesn't fetch over a network, doesn't
know what a unit file is, doesn't migrate state, and doesn't coordinate a
fleet. Those are the slices above, in that order, and each one should land
with its own proof rather than this document's confidence.
