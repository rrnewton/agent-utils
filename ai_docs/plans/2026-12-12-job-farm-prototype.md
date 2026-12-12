# Job farm: a pull-worker prototype now, an honest HTCondor trial beside it

Issue: #3008 job-farm-prototype. Status: design only; no code in the commit
that adds this note. Inputs: GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) and the
`farmd-handoff-20261209` branch it names (one commit, `2a86f5e2`: a local
governor prototype, its HTCondor execute-node configuration, and a phased
handoff plan), a 2026-12-12 survey of this tree and of HTCondor's upstream
manual, and a read of that branch. Where a claim below rests on the branch
or on an issue rather than on code in this tree, it says so.

Amended 2026-12-12 for six later GitHub
[#401 farmd](https://github.com/rrnewton/agent-utils/issues/401) comments
(10:01:24Z–10:32:13Z), detailed in
`2026-12-12-job-farm-containers-wan.md`: the owner decided **option B** —
every job in its own hermetic base image, the HTCondor worker outside that
image, siblings launched through farmd (preferably a restricted
docker-compatible shim), HTCondor fully in charge of scheduling and
lifecycle where it is used, option A's slot toolchain container dropped,
images digest-pinned in a registry with HTCondor owning pull and LRU
through the shim and farmd guarding disk bytes, and the governor owning
desktop detection behind one `FarmLevel`-shaped attribute. The comments'
ClassAd and HTCondor 25 mechanics are from memory and unverified; the
spike verifies them before building on them. Option B settles the
integration shape, conditionally on the hooks existing — whether it also
adopts HTCondor over the hand-rolled farm is an owner decision in the
containers note, so the gated spike below stands until answered. The
prototype as built already runs per-attempt siblings but **never pulls**;
its pull policy is likewise a decision there, not changed by this
amendment. Where text below still prices a slot container or treats
eviction as simply off, this amendment and the containers note win.

## Recommendation, first

Build a small **hand-rolled pull-worker farm** as the prototype that can run
today, and run a **time-boxed HTCondor spike in parallel** under written
pass/fail gates. Do not make either wait for the other, and do not confuse
them: the prototype answers "can we spread whole runs over workers, with
our inputs, vetoes, and verdicts, rootless, starting on loopback today";
the spike answers "should a mature scheduler replace the middle of that,
at its real deployment price".

Concretely:

1. **Slice 1 (this issue's prototype, specified exactly below):** one
   `farmd` binary with `serve`, `worker`, and client verbs; a durable
   file-per-job queue; workers that only dial out and claim only when the
   local box says yes; token authentication on a loopback-only listener;
   whole runs as the unit; a git bundle as the input; leases with fencing;
   logs and artifacts back; cancellation. It is testable end to end on one
   machine with two workers, and nothing in it needs root, a container
   runtime, or a network anyone else can reach.
2. **The HTCondor spike (scratch, not main):** a pinned, rootless,
   containerised local pool — central manager plus submit point and two
   execute clients — judged by the eight checks in "HTCondor spike" below,
   inside a stated time box. Its result is a report and a decision, not an
   adoption by momentum.
3. **The boundary that makes reversal cheap:** the job record, the input
   contract, the worker profile, and the result contract are ours and stay
   fixed across backends. A scheduler — ours or HTCondor — only decides
   which eligible worker gets which job, holds the lease, and moves bytes.
   Replacing the middle therefore discards the queue and claim code (the
   small part) and keeps submission, materialisation, execution, evidence,
   and verdicts (the part HTCondor never provides anyway).

Why not HTCondor first, when the handoff phases assume it? Because the
assumption is exactly what is unproven. The handoff's own decision D4 says
the trial had two of ten checks passed, none failed, and the rest unrun —
and the branch does not enumerate the ten, so neither the two passes nor
the eight gaps can be reconstructed or credited. Upstream's
[install-as-user page](https://github.com/htcondor/htcondor/blob/main/docs/getting-htcondor/install-linux-as-user.rst)
says a user install "is always self-contained on a single machine; if you
want to create a multi-machine HTCondor pool, you will need to have
administrative privileges on the relevant machines", and its
[admin quick start](https://github.com/htcondor/htcondor/blob/main/docs/getting-htcondor/admin-quick-start.rst)
adds "we also don't recommend creating an entire pool out of unprivileged
installations", with a `sudo`-per-role recipe and TCP 9618 between
machines, while the
requirement here is rootless, normal user, no root needed. The branch shows
a rootless tarball execute node can be made to run, which proves possible,
not supported, and leaves the central manager, token issuance,
containerisation, cgroup nesting, and dispatch latency all unproven. A
prototype that must work today should not stand on that stack of unknowns;
a spike is how the unknowns get retired without betting the prototype.

Why not hand-roll and forget HTCondor? Because HTCondor is genuinely good
at the layer we lack — matchmaking, fair share, file transfer, and
especially CCB connect-back for NAT-bound execute boxes — and the governor
work in the handoff was designed around it. If the fleet grows, adds
machines we do not administer as our own user, or needs Windows execute
hosts or flocking between pools, hand-rolling stops being the cheap option.
The spike keeps that door measured rather than argued.

## What exists, honestly scored

### The farmd handoff branch

A credible local governor, not a job farm. The crate is standalone,
zero-dependency Rust with two source files; its CLI is
`daemon|status|gaming|label|report|config`. There is no bootstrap,
register, submit, server, container manager, or benchmark in code — those
are phases in the plan. Every 200 ms the governor combines a loopback
helper, a manual override, a busy hook, and aggregate cgroup CI detection
into an Idle/Desktop/Gaming decision; it writes `cpu.max`, logs JSON
decisions, and defaults kills to a dry-run `WOULD kill` per episode. Live
kill mode still contains whole-cgroup `cgroup.kill`, so it must stay off.
Two limitations matter for any design that adopts it:

- On native Linux without a helper, host CPU, memory, GPU, and presence
  are invisible, so the box reads Idle unless CI, the busy hook, or a
  manual override fires. The governor yields idle capacity *to* local CI;
  it does not distribute CI, and its probe blocks all farm work while
  local CI is busy, which is binary where evening load is not.
- The HTCondor probe trusts the last decision line indefinitely. If the
  governor dies after writing "allowed", the probe never fails closed on
  staleness. Any reuse fixes that first: a decision older than a stated
  bound is "not allowed".

The Bash installer beside it is more functional than the Rust lifecycle:
idempotent user slices, a ledger of created artifacts, `doctor`, a guarded
`leave`, a mode-600 token, a checksum-pinned HTCondor 25.0.15 tarball, and
a rendered execute config with IDTOKENS, required encryption and
integrity, CCB outbound to the collector, a project allow-list,
`PREEMPT = False`, and one non-partitionable slot per box — one job per
machine regardless of cores. HTCondor itself runs on the host under systemd
and vanilla jobs are host processes; containerising it is the plan's phase
2, unbuilt. Commit-claimed tests are unit and stub suites; live harnesses
for acceptance, eviction timing, start time, and fair share exist but are
not evidence by themselves, and token joining, fair share, and real-CI
reaction were not live-proven on Linux. Adopt the governor's policy and
the execute configuration as inputs; do not adopt the phase order, which
ports an installer before proving a pool.

### This tree

Almost every hard local piece exists, and no cross-host scheduling piece
does. There is no job queue, no worker, no scheduler across hosts, and no
non-loopback server at all (the only `TcpListener` binds in `rs/` are
loopback). A farm is mostly a queue, claim/lease, and transport problem,
not an execution problem.

- **local-ci-hub** is an evidence ledger plus a single-host run engine:
  admission, exact-commit materialisation with commit and tree verified,
  supervision in its own process group with a durable log, and a terminal
  ledger row (`rs/local-ci-hub/src/run_engine.rs`). Could-not-run is a
  first-class handle (exit 75, no ledger row) — never a red, never a pass —
  which is exactly the farm's "worker died or host refused" versus "tests
  failed". It has no server, no queue, no auth, and no pending-job state;
  the commit must already be on the executing host, and v1 does no
  submodule initialisation. It is the worker body and the result record to
  reuse, not a queue to extend: adding pending/claimed state, leases, and
  a listener to a ledger would couple evidence integrity to scheduling
  bugs.
- **dagrun** already extracts the parallelism inside one host, and its
  steps share a checkout, target directories, and caches
  (`rs/dagrun/src/scheduler.rs`). Shipping individual steps to other hosts
  pays checkout and cold-cache costs per step and needs artifact transfer
  between steps. The cheap unit of farm work is a whole run; step-level
  distribution is a later, measured decision. Its ambient `/proc` and PSI
  capture is the natural worker load signal, and its cgroup containment
  (child cgroup per step, `cgroup.kill`, orphan custody) is what any
  executor must preserve or prove equivalent.
- **`scripts/gate.py`** is the real single-host queue policy: counting
  slots plus an exclusive class, tiers with FIFO inside a tier, aged
  rerun protection, an interleave rule, `queue --explain`, and start-only
  vetoes a central scheduler cannot see — blackout windows, a memory
  floor, deferral to a protected validation, measurement holds, all
  fail-closed. The consequence decides the farm's shape: a scheduler that
  *assigns* a job to a host can have it sit in local deferral for hours
  while holding a farm lease. A worker must claim only when local
  admission will actually grant, or the lease must be short and
  surrenderable.
- **#2998 deterministic-resource-provisioning** is design plus a slice 0
  sampler, about lane provisioning on one host for one user. Nothing in it
  moves work between hosts, and the farm must not wait for it — but it is
  the best in-tree thinking on the problems a farm queue re-meets, and
  this note borrows its decisions: grant/queue/refuse with numbers, file
  per record over SQLite, compare-and-swap with fencing generations,
  write-ahead intent, tiers as time credits with aged protection decided
  before priority, and shadow mode before enforcement.
- **agent-teams** is the authenticated cross-host channel: SSH forced
  commands, a per-host key, peer identity from which key authenticated
  rather than from a payload claim, verb framing with Answered /
  NotDelivered / Ambiguous outcomes, and a receiver claim ledger
  (`rs/agent-teams/src/route.rs`). It is message-sized, with no streaming
  or bulk transfer. Reuse the pattern, not the tool.
- **merge-queue** supplies the daemon discipline (poll cheaply holding no
  lock, one daemon per state directory by exclusive flock, heartbeat,
  status that never claims a stale daemon is running) and is a natural
  farm consumer: its batch validations are large exact-tree jobs, provided
  deferral and protection semantics are honoured. **tick-hub** can drive a
  sweeper and report health; it queues nothing.

The fourth-authority warning runs through all of this. Gate slots, dagrun
memory and cores, and image reservations already divide one host; a farm
that also admits by its own arithmetic is a fourth admission domain, the
proliferation #2998 deterministic-resource-provisioning warns against. The rule for every shape below,
HTCondor included: **the farm decides placement, the box decides
admission.** A worker advertises what local authority will grant now, and
no farm lease overrides a local veto.

## The options

### HTCondor underneath, wrapper above

Apache-2.0, actively released in several maintained series, and built for
exactly the missing layer: ClassAd matchmaking (bilateral
`Requirements`/`Rank`, partitionable slots), accounting groups with quotas
and smoothed core-share fair share, sandbox file transfer without a shared
filesystem, IDTOKENS and other auth methods, per-job cgroup v2 limits,
DAGMan, flocking between pools, and CCB. CCB is the strongest single
argument: a daemon that cannot accept inbound TCP registers with a
collector over a persistent outbound connection and is asked to connect
back, and recent streaming mode relays the both-sides-private case without
decrypting it. The handoff execute config already uses this shape, with
the governor owning the box and HTCondor only matching and running jobs,
eviction off.

The disqualifiers are deployment and fit, not capability:

- **Rootless multi-machine is the unsupported path.** An unprivileged
  install is documented as single-machine; a pool wants administrative
  installs, root-owned config and signing key, and TCP 9618 reachable.
  The branch proves a tarball execute node runs rootless, but the central
  manager example still puts the IDTOKENS signing key under `/etc/condor`,
  and nobody has shown the whole pool — manager, submit point, clients,
  containers — rootless. Running unsupported is a risk someone must accept
  in writing, with an upgrade story, not a detail.
- **Identity and toolchains.** Jobs run as the submitting user only when
  UID domain and UID agree, otherwise as `nobody` or slot users, and
  unprivileged daemons cannot switch UIDs. Our runs need the user's
  toolchains, caches, git credentials, and systemd user session; a
  slot-user job has none of those by construction. A rootless single-user
  pool sidesteps this by making everyone the same user, which is also its
  trust ceiling.
- **A fourth admission authority, unless wired carefully.** HTCondor sees
  none of the gate's vetoes except as policy expressions someone writes
  and keeps true. The governor probe is that wiring for backfill, and it
  is currently binary and staleness-blind. Either HTCondor replaces gate
  admission on execute hosts — a much larger migration than a farm — or
  the probe must become a faithful, fresh advertisement of local
  admissibility, which is the same work the pull worker does natively.
- **Currency and latency.** Fair share is cores over time, not memory,
  disk, or exclusivity, so a few huge memory-bound gates are priced badly;
  with a couple of slots per host it mostly decides who waits, which
  credits plus protection already do legibly. Negotiation is periodic —
  the handoff examples negotiate every 10 s — tunable, never the
  sub-second claim a poll loop gives, and possibly dominant for small
  checks. Preemption enforces share against running jobs; evicting a
  nearly-done validation is usually a loss, and the handoff turns it off.
  The later comments name preemption as part of HTCondor's value and gate
  suspend/vacate/remove reaching the sibling, so the spike proves the
  mechanism on a sacrificial job while production eviction stays off until
  the owner decides which classes it may touch.
- **Containment collision.** HTCondor creates job cgroups itself, not via
  systemd, while dagrun re-execs into a `systemd-run --user` scope and
  wrkslots expects its own slices. Whether boxed dagrun inside a job keeps
  its caps, `cgroup.kill`, and orphan custody is a probe, not an
  assumption, and the failure mode is silent unboxed fallback.
- **Container per slot was a compromise, and is dropped.** The handoff's
  option A put the execute daemon plus a job toolchain in one container
  per slot, so jobs shared its lifecycle and image and the slot was typed
  by that image. The owner has since decided option B (amendment above):
  per-job hermetic siblings through farmd, HTCondor keeping lifecycle.
  What the spike must now price is the seam — a restricted
  docker-compatible shim, wrapper/hooks, or a configured container
  universe, none verified against HTCondor 25 — plus where the daemon
  itself runs, which the decision leaves unstated.
- **What it never gives:** exact-commit inputs, receipts and could-not-run
  semantics, known-red evidence, merge-queue protection, lane
  provisioning, queue explanations in our vocabulary. The wrapper is most
  of the job record, input, and result logic anyway; what HTCondor saves
  is claim, lease, reaper, and transport. For an open-source tree the
  weight is also real: many C++ daemons, two more languages (config macros
  and ClassAds), per-distribution packaging, pool upgrades, and an
  operator who can debug a job silently not matching.

None of this is a verdict. It is the list the spike must price.

### Hand-rolled pull workers

Workers poll out; nobody dials a worker. A queue host holds file-per-record
state and answers short locked transactions; a worker claims only when
local admission would grant, materialises the input, runs a
worker-configured profile, renews a fenced lease, learns of cancellation
on renewal, and reports a terminal handle. Costs: polling latency (seconds,
irrelevant beside minute-to-hour jobs), one reachable queue host, and we
own lease and reaper correctness. Gains: no root, no new auth beyond a
token on loopback and SSH beyond it, NAT-trivial for workers because a
worker that only dials out never needs connect-back, every local invariant
preserved, and each piece has an in-tree precedent. The scale ceiling is
hundreds of hosts, poll-bound — orders past the need.

Rejected shapes, briefly: **SSH push dispatch** needs inbound SSH to every
worker and a dispatcher whose advertisements age between offer and start.
**Git as the queue** has claim contention, push latency, history bloat from
heartbeats, and nowhere for leases to expire; keep git for evidence.
**An HTTP hub with tokens or mTLS** would be this tree's first
network-facing server and first self-owned TLS and abuse surface, justified
only by clients that cannot SSH; if ever needed, it goes behind the same
verb protocol so queue logic does not fork.

### Extending what we have, and other systems

Extending local-ci-hub, dagrun, or the gate into a farm is covered above:
reuse the run engine and ledger, the local executor, and the local
authority respectively, and put the queue in none of them. #2998 deterministic-resource-provisioning supplies
policy and state discipline, and its ledger may one day be the worker-side
authority the advertisement reads; the farm must not wait for it.

Of public systems: Slurm assumes administered clusters and root; Nomad and
Kubernetes schedule services and containers under an operator we do not
have; BOINC is for untrusted volunteers and replicated work; Buildbot,
Jenkins, and Buildkite are CI servers whose agents, verdicts, and evidence
would replace rather than reuse the hub; GitHub-hosted and self-hosted
Actions runners are a consumer of a farm (below), not the farm, because
the queue, labels, and priorities would be GitHub's and non-CI batch work
would not fit. HTCondor is the only serious buy, which is why it gets a
spike rather than a paragraph. When the first `farmd` code lands it must
carry `common/docs/farmd/RELATED_WORK.md` making this comparison properly;
this note deliberately does not create user documentation for a tool that
does not exist yet.

## Design decisions that hold for either backend

**Trust and authentication.** Remote execution is intentional code
execution; say it plainly. A submitter who can name an arbitrary command
has a shell as the worker's user, so the job record never carries a
command. It names a **profile** — a worker-configured, named argv template
with its allowed classes and ceilings — and an input. Even then, a
repo-run profile executes code from the submitted commit, so submit rights
are trust in commit authors, not a sandbox. Identity always comes from the
credential (token in slice 1, SSH key later, IDTOKEN under HTCondor),
never from a payload field. Workers keep an allow-list of submitters,
classes, and profiles, and refuse by name. No secrets in job records,
command lines, or logs; a secret a job needs (a just-in-time runner token,
say) is fetched by the fenced attempt at start, short-lived, and never
persisted in queue state. Unowned or untrusted boxes are out of scope until
per-job container isolation, enrollment, revocation, and result attestation
exist; a registered name string is not attestation.

**Wide area, NAT, connect-back.** Somebody always runs a reachable
endpoint: the queue host for pull workers, the collector for CCB. Pull
workers and CCB clients both dial out and need no inbound port; pull is
simpler because there is no connect-back to broker. If the queue host
itself is unreachable from a worker, the answer is a reachable host or a
relay, under either backend — no shape here performs NAT traversal magic.
Offline is normal: a worker that cannot reach the queue starts nothing
new, finishes or abandons current work by lease rules, and rejoins by
claiming again; the queue needs no enrollment ceremony beyond credential
issuance and revocation.

**Job specification.** Whole runs only. A record names an idempotency key,
label, class (`ci`, `batch`, `backfill`, `benchmark`), profile, input,
declared resources (CPUs, memory, disk, exclusive), requirement labels,
timeout, maximum attempts, and declared output paths. Class carries the
owner's ordering intent — CI is never preempted mid-job, a whole-machine
benchmark drains a box by stopping new claims rather than killing running
work, backfill takes what is left — but class is data in configuration,
and no consuming project's names or settings enter this tree. Oversize
jobs refuse by name at submit when no registered worker could ever fit
them, rather than queueing forever; refusal ran nothing, failure ran and
failed.

**Input and artifact transfer.** The input is an exact commit, never a
prefix or branch, delivered as a content-addressed git bundle in slice 1
and verified by hash, then by HEAD, tree, and cleanliness after checkout.
Dirty trees are not an input: a submitter commits, or a later helper makes
a snapshot commit explicitly and names it. A full bundle of a large
repository is knowingly wasteful; fetching the commit from a configured
origin or a warm per-worker clone, with the bundle as fallback for unpushed
commits, is a named gate before real validation runs on the farm, with the
bundle size and transfer time measured, not guessed. Outputs are declared
paths only, capped in total, hashed; undeclared files stay on the worker.
Caches are worker-local warmth, advertised as affinity rank, never a
correctness input.

**Scheduling, fairness, load.** Deterministic from durable records and
explainable per job, in #2998 deterministic-resource-provisioning's currency rather than core-share: tiers as
time credits, aged protection decided before priority, quotas per submitter
when more than one submitter exists. A job is protected against the pool
and claimed only by a worker that fits it; a worker that cannot fit the
protected job is not blocked from disjoint work. Load enters as the
worker's own advertisement — slots free, veto state, ambient pressure —
refreshed at claim time, not as a central estimate. The governor, when
adopted, becomes one admissibility input among these, with a staleness
bound; it throttles before anything kills, and its binary busy hook must
not be the only signal for CI-class work.

**Leases and failure.** A claim is a time-bounded, renewable lease with a
fencing generation. Lease expiry is not proof of death: an expired attempt
may still be running, so results, logs, and artifacts are accepted only
from the current generation, duplicates are harmless, and a stale report
is rejected and recorded. Attempts are bounded; exhaustion is could-not-run
with the attempt history, never a test failure. The queue host is a single
point of scheduling, not of execution: running work is detached and
lock-owned on workers, state is file-per-record with atomic publish, and a
restarted server reconciles from records and lease times. High
availability is explicitly not bought at this scale.

**Logs and cancellation.** Logs stream by offset under a cap with an
explicit truncation marker, so a client can follow a running job and a
finished job's log is durable on the queue host; evidence bounds mirror the
gate's. Cancellation is a tombstone the worker learns on renewal: stop the
job's own proven process group or recorded container, grace, then kill,
and report `aborted` with proof of what was signalled. Signal safety is
inherited, not reinvented: never signal a group unless it is the child's
own verified group, never pid 0, 1, or -1, and kill only containers the
worker itself created, by recorded ID.

**Containers.** Three honest tiers. Host processes under existing cgroup
containment preserve toolchains and cache warmth and are right for trusted
own-code on own boxes; that containment is an accident boundary, not a
security boundary. A per-job container from a digest-pinned image, limits
at the container or slice layer, is required before untrusted code,
unowned boxes, or opportunistic desktop capacity, and its cold-cache cost
is measured before CI is forced into it. Option B makes that per-job
sibling the HTCondor lifecycle too — no persistent slot toolchain
container — while whether "virtually every job" retires the host tier, and
whether the hand-rolled farm ever pulls an image, stay owner decisions in
the containers note.

**Runner population, not jobs.** Running a hosted CI system's work on the
farm is two-level scheduling: the farm schedules ephemeral runner
containers, each taking exactly one hosted job with a just-in-time token
and exiting, and a controller manages the population size — target queued
plus running, capped at the workflow graph's width — rather than submitting
one farm job per hosted job. Farm priority places runners against batch and
benchmarks; a benchmark drains. This is a later controller over the same
job record, with its own open questions (token delivery per attempt,
watcher auth and rate limits, labels, graph-width computation, scale-up
lag), and slice 1 must not pre-build it. The longer arc — the farm running
its own finer-grained graph with one minimal hosted-facing runner posting
checks — waits for measured step-level costs.

**Open-source deployment cost.** The hand-rolled farm is one more binary in
a tree that ships its own daemons: no root, no system packages, state under
the user's directories, uninstall by removing what a ledger recorded.
HTCondor is an external system dependency with pool administration; that
cost falls on every adopter, not only us, and belongs in the spike report
beside the feature list.


**What is reused from the handoff, and what is not.** Sound and adopted as
design, scrubbed of project settings: the governor's pure Idle/Desktop/
Gaming policy and decision log, throttle before killing, dry-run kills,
a ledger of everything created so uninstall removes exactly that, strict
configuration, a mode-600 token handed over on standard input, checksum
pinning, the execute template's IDTOKENS, required encryption, CCB
outbound, allow-list, and `PREEMPT = False` for the spike. Not adopted:
whole-cgroup live kills, the staleness-blind probe, one slot per box, a
permissive config parser that silently defaults, the installer-first phase
order, and any consumer name or setting.

**Per-job or runner population: decided, per setting.** (a) A small
three-machine local CI farm — one queue host, workers on each machine,
trusted own code — schedules **per-job whole runs** directly. A runner
population would add a second scheduler, a hosted queue's labels and
latency, and just-in-time tokens to move work we already describe exactly;
it buys nothing until hosted checks must be the record. (b) An open-source
wide-area farm, under assumptions marked as such — adopters run their own
queue host, workers are their machines or explicitly enrolled, code may be
untrusted, and no shared filesystem or inbound worker port exists — also
starts per-job, because the job record is the portable contract; the
population controller is an optional consumer for hosted CI, never the
core. If those assumptions fail (volunteers, mutually distrusting
submitters, hundreds of hosts), that is a different system and a reason to
revisit HTCondor or BOINC-shaped replication, not to stretch slice 1.

**Pinned containers: a gap, not a slice 1 claim.** A digest-pinned per-job
container is the required tier for untrusted or unowned capacity, but
rootless runtime availability, cgroup delegation inside it, image
distribution, and cold-cache cost are unproven on the target boxes, and
proving them is spike check 5 plus a named executor gate. Slice 1 therefore
runs trusted host processes and says so; if the container gate passes, the
executor gains a profile-level image digest without the queue changing.

## Slice 1: the prototype, exactly

A new Rust crate `rs/farmd`, one binary, roles `serve`, `worker`, and
client verbs. It reuses workspace serde and hashing dependencies and std
networking; no HTTP framework, no async runtime, no database, no container
runtime, no governor import. The name keeps the handoff's D1: the governor,
scrubbed and with its staleness fix, later lands in this binary as a worker
admissibility input, not as a second daemon.

**Protocol.** One request per connection: a single-line JSON header (at most
64 KiB, strict fields, `schema: "farmd/wire/v1"`, verb, token, blob length
and SHA-256 when a blob follows) plus the raw blob bytes; the response has
the same framing. The same verbs must be servable over stdio later
(`serve --stdio`, for an SSH forced command) without queue logic changing,
so transport and transaction code stay separate from the first commit.
Verbs: `submit`, `claim`, `renew`, `append-log`, `upload`, `get-blob`,
`report`, `cancel`, `status`, `queue`. Every error is a named refusal with
the numbers; malformed, oversize, or hash-mismatched input changes no state.

**Authentication.** `farmd token mint --id <id> --role
submitter|worker|admin` generates a 256-bit token, stores only its SHA-256
in server state, and prints it once; clients read it from a mode-600 file,
never argv. The server derives identity and role from the token, compares
hashes in constant time, logs no token, and checks role and ownership per
verb (a submitter sees and cancels its own jobs; a worker acts only on its
current fenced attempt; admin sees all). `serve --listen` accepts loopback
addresses only and refuses anything else by name. There is no TLS and no
wide-area claim in slice 1: loopback is the security boundary, and the
token proves the protocol's identity plumbing, not network safety.

**State.** Under a configured state root, one collection per directory:
`jobs/<id>.json`, `blobs/<sha256>`, `logs/<id>.log`, `workers/<id>.json`,
plus the token registry and one lock. Each verb is one locked transaction;
records publish by write-temp, fsync, rename; a corrupt live record refuses
server start by name rather than being skipped. Restart recovery is reading
the records back: queued jobs stay queued, running jobs live or expire by
their lease times. Submission is idempotent on (submitter, idempotency
key): a repeat returns the existing job, and a repeat with a different body
refuses by name.

**Job record (`farmd/job/v1`).** Server-assigned id and sequence; submitter
from the credential; idempotency key; label; class; profile name; input,
either `none` or a git bundle blob hash with full commit and tree ids;
resources (CPUs, memory bytes, disk bytes, exclusive); requirement labels;
timeout seconds; maximum attempts (default 3); declared output paths
(relative, no `..`); state, attempt history (worker, fencing generation,
lease expiry, outcome, reason), log bytes and truncation flag, artifact
manifest (path, hash, bytes), and timestamps from the server clock. No
command, no environment, no secret, ever.

**Scheduling in slice 1.** Deliberately the smallest honest policy, with
the seams for #2998 deterministic-resource-provisioning's: effective time is submission time minus a configured
per-class credit; eligible jobs order by effective time, then sequence; a
job older than a configured bound (default 30 minutes) is protected, and a
worker that can fit a protected job must take the oldest such job before
any unprotected one, while a worker that cannot fit it may take disjoint
work. Eligibility is profile present, labels a superset of requirements,
resources within the worker's advertised free capacity, exclusive only on
an empty worker. No quotas and no usage accounting until a second submitter
is real. `queue --explain` says for each job why it waits (no eligible
worker, protected job ahead, all fitting workers full or vetoed), from the
same records the claim pass reads. If workers are registered and none could
ever fit a submission statically, submit refuses by name with the numbers;
with no worker registered it queues, and says so.

**Worker.** Configuration is strict JSON, unknown fields refused: state
directory, slots, total CPUs and memory, labels, an optional veto file, and
profiles (name to argv template and allowed classes; placeholders
`{checkout}`, `{work}`, `{job_id}` only). The worker registers its static
capacity, then loops: if a slot is free, the veto file is absent, and no
exclusive job is running, claim with its free capacity and profile names;
otherwise poll again after a configured interval (default 500 ms). The veto
file is slice 1's stand-in for local authority — a test can touch it, a
later slice replaces it with the gate and governor — and the claim path
must not learn any other way to start work. On a claim the worker fetches
the bundle by hash, verifies it, clones into a fresh per-attempt directory,
checks out the exact commit detached, verifies HEAD, tree, and cleanliness,
and only then runs the profile argv with no shell, in its own proven process
group, stdout and stderr to the job log. Setup or verification failure is a
could-not-run attempt; a nonzero exit is a failure; timeout kills the proven
group after a grace and is a failure naming the timeout, not retried.

**Leases, logs, artifacts, cancellation.** Lease default 15 s, renewal every
5 s, both configurable so tests run in seconds; the server clock decides
expiry. Renewal carries progress and returns any cancellation tombstone.
Log chunks append by expected offset under a per-job cap (default 8 MiB)
with a truncation marker; a wrong offset refuses by name. Declared outputs
that exist upload individually (default total cap 64 MiB) before the final
report; missing declared outputs are named in the report, not silently
dropped. Cancelling a queued job ends it `cancelled`; cancelling a running
job sets the tombstone, the worker stops its proven group and reports
`aborted`, and a lease that expires under a tombstone aborts rather than
requeues. An expired lease without a tombstone requeues while attempts
remain, else ends could-not-run with the history. Reports, logs, and uploads
from a stale fencing generation are rejected and recorded.

**Acceptance tests, all on loopback, no root, no container:**

1. Auth: no token, wrong token, worker token submitting, and submitter
   reading another submitter's job each refuse by name; a non-loopback
   listen address refuses to start.
2. Spread: one server, two workers with distinct identities and two slots
   each, eight identical synthetic-profile jobs (a few seconds of work,
   output naming the worker): all succeed, both workers ran work, wall time
   beats serial, and every output returns hashed.
3. Git input: a job over a temporary repository's exact commit, submitted
   as a bundle the workers have never seen, prints the commit from its
   checkout; a tampered blob and a wrong tree id each end could-not-run,
   never failure.
4. Veto and drain: with the veto file present a worker claims nothing and
   `queue --explain` says so; touching it mid-run lets the running job
   finish and blocks the next claim, and draining one of two workers leaves
   the other completing the queue. The evidence a prototype report must
   show is exactly submit, run, and collect; two workers load-balancing;
   failure and retry; and drain — with counts and wall times, before any
   larger implementation is proposed.
5. Lease and fencing: killing a worker mid-job requeues the job to the
   other worker; a replayed report from the dead attempt's generation is
   rejected; attempts exhausted ends could-not-run.
6. Cancellation and timeout: a running job cancels to `aborted` with its
   process group gone; a job past its timeout fails naming the timeout; no
   test signals anything but a job's own proven group.
7. Durability: restarting the server with queued and running jobs loses
   none; a duplicate submission returns the same job; a corrupt live record
   refuses start by name.
8. Policy: class credits order a fresh `ci` job ahead of fresh `backfill`;
   an aged protected job beats a fresh `ci` job on a worker that fits both;
   an oversize job refuses at submit when a worker is registered.

**Explicitly not slice 1:** a second machine, SSH transport, TLS, containers,
the governor, gate or hub integration, real validation, runner populations,
quotas, step-level distribution, Windows, unowned boxes, high availability.
Each has a gate below or in a later issue; none may be smuggled in as a
flag.

## The HTCondor spike, in parallel

Scratch only, nothing installed system-wide, no broad installs on a shared
box: a digest-pinned rootless container image built from a checksum-pinned
HTCondor tarball, usable as central manager plus submit point or as execute
client (scratch packaging, which does not decide whether a production
daemon is boxed or a host process), reusing the handoff's execute
template, allow-list, and
`PREEMPT = False` (check 6's sacrificial lifecycle job is the one named
exception, in scratch configuration only), with the probe's staleness
fixed. Time box: two
engineer-days inside one week, stopping at the first hard failure, ending in
a written report with denominators whether it passes or not. The
handoff's two-of-ten trial is not credited; these checks replace it.

1. **Provenance, rootless build, and ClassAd verification.** Pass: pinned
   version, checksum, and licence recorded; image builds and runs with no
   sudo and no system package; sizes measured; and the containers note's
   verification list answered against the pinned HTCondor 25 — requests
   and duration, partitionable slots, cgroup share versus cap, the
   `DOCKER` shim knob and its real command set, wrapper/hooks, container
   universe, image pull/LRU and `CachedImages`, startd cron/`START`/
   `KeyboardIdle`. Fail: any step needs root or an unpinned download, or a
   remembered mechanic the design needs does not exist.
2. **Pool forms, authenticated, in option B's shape.** One server and two
   clients, separate IDTOKENS, encryption and integrity required, no
   filesystem trust between them, jobs as per-job siblings through farmd
   with no runtime socket and no slot toolchain image; the daemon's own
   placement (host process or its own container, and the shim channel if
   boxed) named. Pass: both clients advertise; a wrong token and a
   disallowed project never run. Fail: the manager or token issuance needs
   root, a root-owned path, or shared-filesystem trust to work at all.
3. **Spread and latency.** Eight identical self-contained jobs with an input
   file and a returned checksum. Pass: all return, both clients ran work,
   wall time beats serial, and submit-to-start p95 is at most 15 s with
   tuned intervals, pool CPU cost recorded. Fail: p95 over 30 s (it may
   still suit batch; it does not suit small CI checks, and the report must
   say which).
4. **Governor and veto.** Pass: the governor's one attribute
   (`FarmLevel` or `FarmBackfillAllowed`) blocks the classes it should
   while running jobs finish or throttle; a stale or missing level fails
   closed within its bound; no production eviction occurs. Fail: policy
   needs a second, divergent copy of local admission arithmetic.
5. **Containment and the shim boundary.** Pass: per-job limits nest under
   the governor slice under a memory and CPU hog, with one authority per
   layer; the shim refuses an unrecorded container however labelled, an
   unrecorded or in-use image, a tag, an unconfigured registry, and a
   socket/host-network/unlisted mount; dagrun inside a job keeps its caps
   and `cgroup.kill` or a proven equivalent, with no silent unboxed
   fallback. Fail: limits or kill custody are lost quietly.
6. **Failure, cancellation, and lifecycle.** Pass: killing a client mid-job
   requeues and completes elsewhere, duplicate execution is visible and
   harmless under our idempotency, cancel latency is measured, and
   HTCondor's own suspend, vacate, and remove reach a sacrificial sibling
   with exit codes and file transfer still HTCondor's (capability only;
   eviction policy stays off). Fail: a job is lost, or a stale result can
   overwrite a current one.
7. **Real input and images.** One hermetic repository check delivered as a
   bundle with no shared filesystem, logs and artifacts back, transfer
   size and time measured; a cold machine pays a digest-pinned registry
   pull through the shim, a warm one is preferred if `CachedImages` is
   built, and LRU-by-count plus the disk-budget guard are observed. Pass:
   exact commit verified in the job. Fail: the wrapper needs a shared
   checkout to be practical.
8. **Second machine and admin cost.** Only if 1-7 pass: one unchanged client
   on a second machine, changing only server address and token, dialling out
   through CCB with no inbound client port, token renewal and revocation
   exercised. The report prices the operator work honestly — config size,
   debugging a non-matching job, upgrade path, and the written risk of
   running a pool upstream documents as an administrator install. Windows
   is not in the spike and no claim is made about it.

Passing does not auto-adopt HTCondor, unless the owner answers the
containers note's first decision by saying option B already adopted it.
Otherwise adoption needs the spike green *and* a
need the pull farm cannot meet: root or administrator installs with an open
pool port actually granted, a fleet past roughly ten hosts, opportunistic or
Windows capacity we do not administer as our own user, two pools wanting
flocking, or thousands of jobs a day. Reversal cost if that day comes: the
queue, claim, and lease code is replaced by pool config and a submit
wrapper; job records, profiles, bundles, evidence, and verdicts carry over,
and the acceptance tests above become the wrapper's contract tests.

Container and wide-area design, coverage of #401 farmd row by row, the
option B shim/registry/`CachedImages`/`FarmLevel` design, the ClassAd
verification list, prototype alignment and gaps, and the decisions still
needing the owner: `2026-12-12-job-farm-containers-wan.md`. The checks
above carry that note's amendments; check 8 also prices rootless
signing-key custody and registry reachability from a second machine. A
shape that passes only rootful, socket-mounted, in a slot toolchain image,
or with farmd taking over lifecycle fails the owner's rules.

## After slice 1, in gate order

1. **SSH transport and a second machine.** `serve --stdio` behind a forced
   command in the agent-teams pattern, identity from the key; the same
   acceptance suite with one worker on a second machine dialling out, no
   inbound worker port. Loopback TCP stays for tests.
2. **Local authority for real.** Replace the veto file with the gate's
   admissibility and the scrubbed governor (staleness-bounded, throttle
   before kill, kills dry-run until audited); a worker claims CI-class work
   only when the box would grant it locally.
3. **Shadow before real work.** Record what the farm would have claimed and
   where, beside manual placement, with denominators, before it moves real
   validation; measure bundle size and transfer for this repository and land
   origin-fetch or warm clones if the numbers demand it.
4. **Hub integration.** Whole runs execute through the local-ci-hub engine on
   the worker and results land as ledger rows through existing stores;
   could-not-run maps to could-not-run, never to a colour.
5. **Then, and only then:** per-job containers before untrusted or unowned
   capacity, the runner-population controller, quotas when a second
   submitter is real, and step-level distribution if measured whole-run
   placement leaves machines idle.

Open questions no shape answers yet: cache and checkout retention per
worker, whether exclusive or timing-sensitive runs may ever leave their home
box, who may submit and how identity maps to quotas, log and evidence
retention on the queue host, and the dedicated test user the handoff asks
for before live kill tests on a shared box.
