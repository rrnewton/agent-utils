# #410 farm-ci-local-cross-host: HTCondor schedules, farmd executes

[galaxy_preview_int] Written 2026-12-16, after the owner settled the
calls the consolidation plan
(`ai_docs/plans/2026-12-16-farm-mesh-consolidation.md`) left open.
Warm cargo and kache runs earn the same CI credit as hermetic ones,
with their assumptions in the receipt. Cooperation is assumed among
the machines, so the live network design stops treating HTCondor as
the untrusted tier and puts it in charge of scheduling instead.

Nothing here claims a live pool. The shipped backend is still the
loopback demo and the scratch runs `common/docs/farmd/HTCONDOR.md`
describes, setup retries are fake-schedd tested, and the intended
network remains unproven. This note says what to build and what proof
each step owes; it doesn't credit any of it early.

## Cooperation changes the worry, not the bookkeeping

The machines are ours, and a worker lying about its capacity or its
caches isn't the current worry. That retires a class of gates:
self-asserted collector identity stops blocking warm affinity, cached
work stops being reference-only, and the executor grants HTCondor
refuses today (governor, cpuset, devices, identity, seccomp, and
their kin) are unproven in the wrapper rather than forbidden by tier.
They don't get deleted on principle. Each one earns its way in with a
live proof in the container shape below, and the refusal names stay
until it does.

What cooperation doesn't retire is accidents. IDTOKENS, the node
inventory, one quarantined upload per attempt, hash checks at
collect, and profiles that name argv only on the execute box all stay,
because they bound a stale config, a misdirected job, and a broken
transfer just as well as they bounded a hostile one. Data sensitivity
is the real boundary left, and it gets its own section below.

## Who owns what

HTCondor owns the network, the queue, ranking, and dispatch. Its
daemons hold the connections (CCB reversal included), the schedd
holds queued work and its retries, the negotiator matches
Requirements and Rank against advertised capacity, and the starter
moves the job envelope and its inputs. Farmd doesn't grow a second
version of any of that, and cross-host placement in particular stops
being farmd policy the moment a pool is live.

Farmd keeps profiles, the executor, and the records. A job still
names a profile and never a command, the execute box still rechecks
class, network, labels, resources, and allowed submitters against its
own config because ads go stale after matching, and the same executor
launches the per-job sibling container with exact quotas. Durable
records, idempotent submit, the upload ledger, cache receipts, and
every explanation stay farmd's, behind the one `Scheduler` trait, so
the six client verbs don't learn which backend answered.

| Piece | Runs where | Owns |
|---|---|---|
| Central manager and schedd | Server Podman container | Queue, matchmaking, CCB, job transfer |
| Startd and starter | Client Podman container, one per worker | Capacity ads, claims, job lifecycle |
| farmd coordinator | Beside the schedd, same image family | Records, idempotency, CAS, explanations |
| farmd launcher | Host process, one per worker | Profiles, governor admission, executor |
| Job | Sibling container per attempt | The profile's argv, nothing else |

## Condor in Podman, jobs as siblings

Both Condor halves run in Podman from the digest-pinned official
images `HTCONDOR.md` already names, layered with the static farmd
binary (#413 farmd-static-binary) where a wrapper or client needs it.
Pinning by digest is the point: a pool whose schedd quietly moved a
minor version is a scheduling change nobody reviewed. Persistent
volumes hold schedd state and spool on the server and startd state on
each client, IDTOKENS arrive as mode-600 secret mounts that never
ride argv or an image layer, and the advertised address has to be the
host's rather than the container's, which is a spike question below
rather than a config line this note guesses.

The hard seam is the wrapper. A startd inside a container can't
launch sibling job containers without either the host's Podman socket,
which is the host user's whole container authority, or nested Podman,
which puts job storage, id mapping, and cgroups behind two runtimes
and unproves most of what the executor has proven. Neither is
acceptable just because cooperation is assumed; the first hands a
misconfigured job the box, and the second is simply a worse executor.

So the client container gets a restricted farmd launcher socket
instead. The host farmd process owns the worker config, the governor,
and the caching filesystem leases, and the wrapper inside the startd
container hands it a job envelope over a Unix socket in a mode-700
directory mounted into that container alone. The launcher rechecks the
profile against its own config, admits the attempt against the
governor, runs `executor::plan` as the reference worker does, and
returns the result, log, and output bundle through the shared attempt
directory. The job container gets no socket at all. Socket access is
still a capability — anything in the startd container can ask for a
configured profile — so the launcher bounds in-flight attempts per
slot and records every launch, and the spike has to decide whether a
claim-bound nonce is worth its machinery before this carries real
work.

One consequence is worth stating plainly. The job container sits
outside the startd's cgroup, so Condor's slot accounting describes
what was promised, not what the kernel enforced. Enforcement stays
where it already works, in the executor's container quotas and the
governor's job cgroup, and the startd's START policy has to reflect
the governor's level with a staleness bound. A governor that only
refuses at launch would burn setup retries on jobs the negotiator
should never have sent.

## Two worker tiers, by what data they may receive

Workers split by data sensitivity, not by trust in Condor:

- **Internal** workers may receive internal-only inputs, logs, and
  outputs. The schedd belongs to this tier too, because its spool
  holds whatever the pool transfers.
- **Approved-only** workers receive only content with an external
  approval on record. They're cooperating machines in a place
  internal data shouldn't go, which is a different statement from
  untrusted capacity and shouldn't borrow its machinery.

Classification is decided before anything transfers. The submitter's
inputs carry the transfer manifest's classification (`internal-only`,
`external-approved` with its opaque approval reference, or
`undecided`), and the job takes the most sensitive classification
among its inputs and whatever floor its profile declares. Undecided
refuses the submit by name, because a queue is not a place to park a
data decision. Outputs and logs inherit the job's classification,
since a log of internal work is internal.

The gate is bilateral, and both halves run before the starter moves a
byte. The job's Requirements name the tier its classification needs,
and the startd's START policy refuses classifications above its own
tier, so a stale ad or a hand-edited job can't talk its way onto the
wrong box. The wrapper rechecks tier against the envelope before
unpacking, but that's a backstop that catches configuration drift
loudly; by then the bytes have travelled, so it isn't the gate and
mustn't be described as one. Large inputs and outputs that move
through the store instead of the schedd keep the route selector's
existing rule, where classification is judged before availability and
internal content reaches no external route however broken the
internal ones are.

Pool metadata deserves one honest sentence. An approved-only client
can see collector ads, so profile names, labels, job ids, and warm
keys stay safe ids with no paths or free text in them. The tier
boundary covers content; keeping metadata boring is what stops it
from leaking around the edges.

## Warm state feeds Rank

Rank is a preference, never a requirement, and warm state is exactly
the kind of fact it exists for. Each startd advertises what its box
holds, in logical identities only:

- `FarmDataTier`, which Requirements and START judge, not Rank.
- Cached image digests, so a job prefers a box that won't pull.
- Proved kache stores, by logical store id, where the doctor's
  identity proof passed recently enough to mean something.
- Warm target keys, derived by the coordinator from the profile and
  the repository identity, never a directory a payload named.

The job's Rank then prefers a warm target with a proved store on the
same filesystem, then either half alone, then a cached image, with
bounded weights so warmth can't outweigh an order of magnitude of
idle capacity. Priority stays the class mechanism the submit text
already emits; Rank decides which fitting box, and conflating the two
would let a warm batch job jump a cold CI job.

Ads are hints with a staleness bound. A startd cron probe or a farmd
refresh updates them, whichever the spike proves simpler, and an ad
past its bound advertises no warmth rather than old warmth. The
launcher rechecks everything at claim time regardless — doctor
identity, same filesystem, target marker, lease — and the cache
receipt records what actually ran, including the named reason when an
advertised store turned out to be down. A job that matched a warm ad
and ran plain is a slow job with an honest row, not a failure.

## The reference backend stays, in its place

The reference backend earns its keep twice, and neither reason is the
wide area. It's the executable specification the Condor backend is
diffed against, and it's the local fallback that runs with no
external system: one box, a laptop, a test, a pool that's down for
maintenance. That's enough justification to keep it and no
justification to grow it. CCB, matchmaking, fair-share groups, and
partitionable slots are Condor's, and a reference feature that only
makes sense across a network is a sign the work belongs in the pool.

## Migration keeps the live reference running

Nothing cuts over on a flag day, and the live reference farm keeps
taking work through every step below. Routing is configuration per
job class, records stay with the backend that created them, and
`collect` always answers from that origin, so rolling back a step is
a routing change rather than a data migration.

1. **Inventory what's actually live.** Versions, workers, profiles,
   state directories, and job classes, reconciled against the
   records. The operations runbook still describes an old passive
   install with an unreconciled breakdown, and migrating from a
   description instead of an inventory is how a worker gets lost.
2. **Stand the pool up beside it.** Server and one client container
   on the intended network, disposable profiles, synthetic jobs.
   This is where advertised addresses, CCB reversal through a real
   NAT, link drops, IDTOKEN mounts, and the launcher socket get
   proven or sent back. The loopback demo credits none of it.
3. **Compare records on real work.** The same inputs run through both
   backends under separate idempotency namespaces, and result hashes,
   states, refusals, and cache receipts have to agree before any
   class moves. Warm runs compare against plain controls here too,
   with a plain-against-plain repeat to separate nondeterminism from
   a cache bug.
4. **Move one approved-only worker and one job class.** Capacity is
   partitioned while both backends share a box, because a reference
   worker and a startd that each believe they own the machine will
   double-book it; the governor is the one admission answer both
   consult, or the split is explicit in configuration until it is.
5. **Move the internal tier and the remaining classes,** one at a
   time, draining rather than killing: queued reference work finishes
   or is cancelled deliberately, and running work is never preempted
   for a migration.
6. **Make Condor the default and the reference local.** The runbook
   changes in the same step, so the documented deployment and the
   real one don't drift apart.

Each step rolls back by returning its class to the reference queue.
That stays true only while state directories, idempotency namespaces,
and CAS roots stay separate per backend, which is a constraint on the
wiring slices rather than a hope about them.

## Slices, in order

1. The container spike: server and client images by digest, launcher
   socket, advertised addresses, and one real sibling job on the
   intended network, with the governor's level in START.
2. Classification on the submit body and in bilateral matchmaking,
   fake-schedd tested first, then proven live with an internal job
   that an approved-only worker visibly can't take.
3. Warm ads and Rank, after the caching-filesystem wiring can prove
   a store and lease a target. Ranking warmth nobody can verify at
   claim time would be theatre.
4. Executor grants one at a time — governor and cpuset first, since
   validation needs them — each with its live proof.
5. The migration steps above, as operations work with its own
   runbook changes.

The #410 farm-ci-local-cross-host timing lane is still measuring, and
this note claims no numbers from it. Warmth weights, ad staleness
bounds, and any statement about what a cross-host validation costs
wait for those measurements.
