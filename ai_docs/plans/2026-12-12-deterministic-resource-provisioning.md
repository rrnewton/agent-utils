# Deterministic resource provisioning

Issue: #2998 deterministic-resource-provisioning. Status: design plus the
slice 0 sampler and probes
(`ai_docs/reports/measurements/2026-12-12-resource-provisioning-slice0-probes.md`);
no scheduler or enforcement code.
The last section names what blocks which slice, and what nothing blocks.

A lane request should be answered the way a cluster scheduler answers it: a
declared profile goes in, grant, queue, or refuse comes out, with the
numbers, from a program. No agent reads a form, and no agent turn sits
between wanting a lane and knowing whether the host can hold it.

## Problem and measurements

The motivating measurements, supplied as a summary on 2026-12-12 and stated
generically: agent-run admission took a median of 2.7 minutes and a p99 of
34 minutes; re-cut loops did not pass 27% of the time; coordinator go-ahead
had a p99 of 3.5 hours; close-out had a p99 of 4.3 hours. The denominator
and producing command are not recorded in this tree, so these numbers are
motivation, not a baseline. Nothing in this design may claim an improvement
against them; shadow mode re-measures decision latency and outcomes with
denominators, and that record becomes the baseline.

Two distinct defects hide in those numbers, and the design must fix both:

1. **Latency.** A human-shaped review step, performed by an agent, sits on
   the provisioning path. Even a correct review costs minutes to hours.
2. **Correctness.** The review exists because no program knows the host's
   commitments. Declarations are checked against free-space readings, caps
   are sparse or optional, and nothing sums what has already been promised.
   Removing the reviewer without building the ledger would make provisioning
   fast and wrong.

Owner direction: deterministic infrastructure like a cluster scheduler,
never an agent reviewing forms; disk and memory matter most, CPU shares
fairly.

## The strawman, evaluated

The strawman was: a `fleet-reserve` command; an atomic ledger that grants or
refuses disk and memory at once, with numbers; a free-space floor; per-lane
systemd memory caps; grants that expire with the lane unit; evidence paths
excluded by rule; no agent turn on the critical path; fail closed by name;
version zero in shadow beside the current admission for a week.

Kept: atomic vector decisions with numbers, systemd memory caps, evidence
exclusion (bounded, below), no agent turn, fail closed by name, shadow
first.

Changed, with reasons:

- **The command is a ledger, not a new fleet tool, and it has its own state
  root and lock.** One host-installed writer program (working name
  `resource-ledger`) is justified because its clients run from different
  checkouts and editions. Sharing the gate's `admission.lock` is not: a
  ledger decision reads only ledger records, config, `/proc`, `statvfs`,
  and cgroups, and the unlaned partition below deliberately avoids making
  gate count and lane memory one atomic decision, so no gate ticket is ever
  an input. A shared lock would buy contention with every gate poll
  (including its unbounded history scan, `scripts/gate.py:3814`) and no
  atomicity anyone needs.
- **It is not the only disk ledger, and it does not pretend to be.** #2814
  wrkslots-image-reservations owns a per-image admission lock, reservation
  sidecars, and a sum that includes unnamed and deleting qgroups, the
  top-level tree, and a metadata reserve. That sum, not this one, is the
  physical authority for an image. This ledger schedules and queues; an
  enforced disk grant is committed only by consuming a #2814 reservation
  token, so an answered grant cannot then fail disk provisioning for want
  of bytes, and bypassing #2814 is never the mechanism. The protocol is in
  "Disk authority" below.
- **Grants do not expire with the lane unit.** A slot is created unbound, a
  harness restarts, a host reboots, and background children can outlive the
  harness in the same scope. Disk must survive all of that and must never be
  auto-deleted. One grant therefore carries persistent disk components and
  a boot-scoped runtime component, with different expiry rules.
- **The free-space floor demotes to a guard for outside writers.** A floor
  measured at admission reserves nothing and stops no in-flight writer. For
  a fully allocated disk pool it is not even consulted. It remains as the
  physical memory headroom condition, and as a shadow observation for pools
  that are not yet enforcement-eligible.
- **Queue is a real third answer.** Grant-or-refuse alone forces callers to
  poll and lets a later small request leapfrog forever, which is exactly the
  dagrun admission behaviour today (`py/dagrun/admission.py:745`).

## Existing domains, and the reuse decision

There are three admission domains and two audit logs today, the #2814
wrkslots-image-reservations design adds a fourth, per-image one, and none
of them queues a disk-and-memory vector across projects.

- **Gate** (`scripts/gate.py`). One exclusive flock on `admission.lock` in a
  per-user state root (`scripts/gate.py:444`, `scripts/gate.py:3737`);
  `queue/`, `runs/`, `deferred/`, `hold.json`, `history.jsonl`. A shared
  count and exclusivity are genuinely reserved in-lock
  (`scripts/gate.py:4065`). Memory is a start-only check outside the lock
  (`scripts/gate.py:4778`): two gates reading the same `MemAvailable` both
  pass, nothing is recorded, a need that can never fit admits with a warning
  (`scripts/gate.py:3147`), and the need itself is a p90 over all classes
  and commands (`scripts/gate.py:3105`). The slot cap is per-waiter, not
  global, when no host file exists (`scripts/gate.py:3773`). Fairness is
  real but partial: tiers with FIFO inside a tier (`scripts/gate.py:3708`),
  one anti-starvation rule for owner streaks (`scripts/gate.py:3814`), and
  continuous reruns can still starve ordinary tickets
  (`scripts/gate.py:4039`). Identity is a bare pid (`scripts/gate.py:2664`).
  `history.jsonl` and the gate ledger are unlocked audit, not state
  (`scripts/gate.py:4115`, `scripts/gate.py:5133`).
- **Dagrun memory and cores** (`py/dagrun/admission.py`,
  `py/dagrun/reservation.py`). Opt-in byte and exact-core reservations with
  GRANT, QUEUE, REFUSE and proper `(pid, starttime)` identity
  (`py/dagrun/admission.py:269`), in runtime-directory JSON that does not
  survive reboot (`py/dagrun/admission.py:251`). Validation passes neither
  flag (`scripts/validate.py:1166`), limits are measured before the lock
  despite the docstring (`py/dagrun/admission.py:595`), and live headroom
  does not subtract reserved-but-unallocated bytes or an unused reserve
  (`py/dagrun/admission.py:683`). Its lasting contributions are the
  budget-versus-headroom split, refuse-when-never-admissible, and the cgroup
  pattern: `MemoryMax`, swap zero, `memory.oom.group=1`, live readback
  (`py/dagrun/cgroup.py:1448`, `py/dagrun/cgroup.py:2604`).
- **Wrkslots caps.** Sparse per-slot ext4 images, explicitly never
  pre-reserved (`py/wrkslots/slotimage.py:28`); one sparse btrfs worktrees
  image with optional per-slot qgroup limits
  (`py/wrkslots/worktreesimage.py:110`, `py/wrkslots/worktreesimage.py:964`);
  create-time disk floors from one `statvfs` reading (`py/wrkslots/cli.py:6072`);
  optional systemd slice limits, runtime-applied with no readback, nested
  under the caller's enclosing slice, and named without the project so
  identical slot names across projects collide (`py/wrkslots/sandbox.py:633`,
  `py/wrkslots/sandbox.py:676`, `py/wrkslots/sandbox.py:745`). Build caches
  are bind-mounted writable outside every slot ceiling, with no quota or TTL
  (`py/wrkslots/cli.py:6349`, `py/wrkslots/imagecmd.py:2399`). The #2940
  scratch-ttl-reservations tool has real quota arithmetic under locks
  (`py/agent_scratch/core.py:599`) but a sparse image, so its no-overcommit
  claim is arithmetic, not host-space proof, and nothing calls it.
- **#2814 wrkslots-image-reservations, designed.** Per project image: one
  dedicated admission lock on create, raise, and grow; a reservation sidecar
  written atomically before the subvolume exists and removed only when its
  qgroup has disappeared from, or reads zero in, sysfs; a sum over live
  reservations, unnamed qgroups (including the top-level tree) at
  `max(referenced, limit)`, deleting and stale qgroups until returned, and
  a fixed metadata reserve; refusal unless the image file's allocated
  blocks cover its budget size N; and a write-ahead launch record per slot
  incarnation. Any design that sums only its own grants beside that sum has
  two disk ledgers and will eventually answer a grant the image refuses.

**Decision: a separate scheduler with borrowed physical authorities.** The
gate keeps count and exclusivity. #2814 wrkslots-image-reservations keeps
each image. The resource ledger keeps the vector queue, the memory sum, and
the record that ties a lane's disk tokens to its runtime. Dagrun's ledgers
are absorbed by rule rather than migrated: work inside a grant does not use
dagrun admission at all (below), and its exact-core reservation stays a
timing tool, not a provisioning one.

The root is pinned, because an unpinned root is two ledgers.
`~/.local/state/agent-utils/resource-ledger/` by default, or the absolute
`state_dir` in the host config; there is no environment override at all.
`--config` and `--state-dir` exist only together, for tests and disposable
drills, and no sanctioned client passes them. In particular the ledger never
reads `$GATE_ADMISSION_DIR`, never follows the gate's legacy
host-temp directory, and is untouched by `gate admission-dir --migrate`
(`scripts/gate.py:474`, `scripts/gate.py:1440`, #2390
gate-admission-dir-out-of-tmp), whose migration copies a hold and a history
and knows nothing of grants — under a shared root that migration would have
silently stranded them. Inside the root, each growing collection has its own
directory: `requests/`, `grants/`, `pools/` (one snapshot per pool),
`idempotency/`, `spool/` (shadow observations a bounded hook could not
deliver), `observations/` (ingested observations awaiting confirmation),
`quarantine/`, `audit/`, and `archive/`, beside the fixed `ledger.lock`.

Lock discipline is no nesting, in either direction. The ledger holds
`ledger.lock` only for bounded local work: live `requests/` and `grants/`,
a bounded batch of its own `spool/` with `observations/` and
`idempotency/`, pool snapshots, config, `/proc/meminfo`, `statvfs` on
named pools, and `memory.current` for attached runtime. No subprocess, no
`systemctl`, no foreign directory walks or inventory, no extent scans, no
privileged helper, no #2814
wrkslots-image-reservations call. Anything slow or foreign — acquiring a
disk token, refreshing a pool snapshot, provisioning, launching — happens
outside the lock, bracketed by durable intent records (below). Callers
likewise call the ledger before taking their own locks, never while holding
the gate admission lock, an image admission lock, or a wrkslots create lock,
and revalidate their own identity once they hold them. That last rule fixes
the wrkslots create sequence exactly, claim included:

1. Unlocked, compute identity, create `operation_id`, and the intended
   subvolume and bind paths, which are deterministic from the identity.
2. Obtain the grant from the ledger. No wrkslots lock is held.
3. Take the provisioning claim in the ledger (below): compare-and-swap,
   fencing generations, and the write-ahead intent naming that identity and
   those paths, fsynced before `ledger.lock` drops. The claim is taken
   *before* the create lock, never under it, so intent precedes every side
   effect without nesting either lock in the other.
4. Take the wrkslots create lock and revalidate, against the intent:
   identity and slot generation unchanged, paths still the ones that
   identity resolves to, no conflicting active record or journal — an
   exact journal for this grant, tokens, identity, and paths, left by a
   superseded claim, is not a conflict but the adoption case below
   (`py/wrkslots/cli.py:56396`).
5. On any mismatch, write nothing and drop the create lock. Where an exact
   journal already stands there is no abort at all, mismatch included: it
   is resolved against the journal by the reconciler, never cancelled
   around. Otherwise only then call the ledger: `abort-claim` releases the
   claim only when each token still reads unprovisioned in the substrate —
   true by construction here, since no journal exists, but proven through
   the tokens anyway. It then
   cancels the tokens and the grant when the identity itself was lost, or
   keeps both and returns the grant to `granted` on a transient path or
   journal conflict. An abort whose proof fails leaves the intent counting
   for the reconciler; it is never dropped.
6. On a match, the journal is itself the first side effect, so it is
   fenced like any other (below) rather than written under the create
   lock alone. Still holding the create lock, take the side-effect locks
   of every component the journal names, in canonical (grant, role,
   pool) order; check every fence register before raising any, and
   refuse the whole act by name if the claim is below any of them,
   writing nothing. Otherwise raise the registers, recheck that no
   journal exists but an exact one for this grant, tokens, identity, and
   paths left by a superseded claim, and write the journal — or a durable
   adoption record rebinding that exact journal to this claim — citing
   claim and fencing generations, fsynced before the component locks
   drop. A fence refusal is not an abort: the claim was already
   superseded, so the caller drops its locks and reports it, cancelling
   nothing. From a written or adopted journal there is no abort path:
   failures are provisioning failures or a fence refusal on a later act,
   resolved against the journal, never a quiet cancel.

Every other foreign lock follows the same shape: claim in the ledger first,
drop it, take the foreign lock, revalidate the intent, fence the first
durable local record under the component locks, and abort only outside
those locks and only before that record exists.

What cannot be reused from the gate is the lifetime model either. A gate
ticket is a live process polling for itself, and death is release. A lane
grant outlives processes, reboots, and logouts, so it needs durable identity,
a state machine, idempotent provisioning, and a reconciler. Dead-pid reaping,
safe for memory, is destructive for disk and is not inherited.

### File per record, not SQLite

State is dozens to hundreds of live records, every writer serializes on the
ledger flock, and transitions are deliberately single-record: a request is
one file whose state field moves, a grant is one file whose components move.
A scheduling pass that grants several requests persists each grant, with file
and directory fsync, before computing the next against it; a crash mid-pass
leaves earlier grants durable and later requests queued, and the sum
invariant holds at every prefix. Atomic rename per record
(`scripts/gate.py:1131`, with directory fsync made unconditional) meets that
whole transaction requirement. The one genuinely multi-record step, disk
token commit, spans two programs and could not be a database transaction
anyway; it gets an explicit committing state instead.

SQLite would buy transactions and constraints the design does not need, at
real costs. Clients are a per-checkout Python script, a packaged Python tool,
and a Rust binary; a database file invites each to open it directly, where
schema versions skew and a migration run by one checkout breaks another. A
corrupt database blocks everything with no per-record repair. The fail-closed
rule is scoped as tightly as safety allows: a corrupt live request or grant
has unknown pools and bytes, so it blocks all new grants by name until a
person repairs it, as an unusable `runs/` record does today
(`scripts/gate.py:3881`), while releases and reads proceed; an unverifiable
pool pauses only that pool; a corrupt archived record blocks nothing.

History does not accumulate in the scan. A request or grant that reaches a
terminal state is renamed into `archive/` in the same locked transition, so
a pass scans only live records and the scan argument stays true at any age.
`idempotency/<hash>.json` keeps one O(1) tombstone per idempotency key for
90 days, so a retried operation id finds its answer without scanning the
archive; past 90 days operation ids are expired by contract and the
reconciler compacts archive and audit into monthly files in bounded batches
outside the pass. If live counts or lock hold times ever outgrow directory
scans, the escape is an index file rewritten under the same lock, not a
database; shadow mode measures lock hold time so that day is visible first.

### One writer, versioned protocol

Only the host-installed ledger command writes the root, with one named
exception: `spool/`, where a bounded shadow hook that could not reach the
ledger drops one observation file ("Shadow mode" gives the ingestion
protocol). Clients may publish a new spool file under a unique name by a
no-replace atomic rename and do nothing else — never read, modify, replace,
or delete a record, in `spool/` or anywhere —
so the exception is an inbox, not a second writer of state. Callers (wrkslots
create and run, agentctl preflight and its unslotted paths, the gate, the
scratch tool) invoke it with a JSON request carrying a protocol version and
read a JSON answer. There is one scheduler, at one version, and an unknown
protocol version refuses by name instead of being misread. Per-checkout code
never reimplements the fit arithmetic. The price is a subprocess per
decision, which is nothing beside slot creation, and a new top-level tool's
obligations (related work, help, validation routing) in its implementation
slice. Every mutating call names the record version it expects; the ledger
compare-and-swaps under its lock and increments the version, so a stale
caller is refused by name rather than overwriting a newer transition.

## Pools, projects, and declared sizes

A **pool** is one scarce thing on one host, for one user: the memory pool,
and one disk pool per enforcement substrate instance — one reservation
image is one pool, never one pool per purpose carved from the same bytes.
Lane, run, cache, and evidence components on the same image draw on the same
pool as separate tokens; a dedicated evidence or scratch image is its own
pool. Per-user is a real limit, not a detail: none of the existing domains
sees another user, so a pool budget is this user's owner-set share of the
host, never the physical total, unless the host is exclusively theirs. Two
users' budgets summing past the host is an owner configuration error the
ledger cannot see; the headroom condition is the only guard, and the design
says so rather than claiming host-wide determinism.

Several projects, each with its own image, are several pools. A profile
names abstract disk **roles** (`lane`, `evidence`, `cache`, `run`,
`scratch`); the host config maps each project to its pools by role, and a
request names a project, so role resolution is a table lookup, never a
guess. A missing role, an unknown project, two projects claiming one image,
or one project mapped to two lane pools refuses by name. A disk pool's
identity is (host, canonical project identity, the #2814
wrkslots-image-reservations image identity: mount-table filesystem, mount
root, and backing file, never `st_dev`). A replacement image is a new pool
and the old one drains; an image grown in #2814 wrkslots-image-reservations
keeps its pool and raises N under a new snapshot generation. A lane grant
records the pool identity it was granted against, so remapping a project
never moves an existing lane's bytes on paper.

Pools and profiles live in one new sibling host file,
`~/.local/etc/agent-utils/resource-pools.toml`, following the established
skew rule that new host keys never join a file older checkouts parse strictly
(`scripts/gate.py:726`). Unknown keys, unknown schema versions, and
non-positive sizes refuse by name. The numbers below are invented to fix the
format and are not recommendations; slice 0 measurements replace them, and
the scheduler must not care what they are:

```toml
schema = 1
# state_dir = "/abs/path"   # optional; default ~/.local/state/agent-utils/resource-ledger

[pools.memory]
kind = "memory"
enforcement = "shadow"            # or "enforced"
budget_bytes = 137438953472       # this user's share; admitted ceilings sum to at most this
floor_bytes = 8589934592          # physical MemAvailable floor, outside the ledger's promises
unlaned_reserve_bytes = 17179869184  # inside the budget, never sold to lanes
cgroup_overhead_bytes = 268435456     # lane child caps sum to the grant minus this

[pools.project-a-image]
kind = "disk"
substrate = "reservation-image"   # opaque eligibility, see below
side_effect_owner = "wrkslots"    # per role where roles differ; see claims
enforcement = "shadow"
image = "project-a/reservation"   # resolved to the #2814 image identity at snapshot time
cap_bytes = 549755813888          # owner cap; sellable is min(cap, N) minus what #2814 reports
unsold_reserve_bytes = 8589934592 # never granted: emergency evidence and ledger room

[projects.project-a]
canonical_id = "project-a"
pools = { lane = "project-a-image", evidence = "project-a-image",
          cache = "project-a-image", run = "project-a-image" }

[profiles.standard]
memory_bytes = 17179869184
harness_memory_bytes = 4294967296  # work slice is the rest minus overhead margin
disk = { lane = 68719476736, evidence = 2147483648 }  # caches included, see below
cpu_weight = 100
tasks_max = 8192

[quotas.default]
lane_count = 8
memory_bytes = 68719476736
# [quotas."<owner>"] overrides, per pool or per role
```

A disk pool deliberately has no `budget_bytes` or `metadata_reserve_bytes` of
its own. N, the metadata reserve, and the encumbrances are reported by #2814
wrkslots-image-reservations in the pool snapshot; duplicating them in this
config would be a second source of truth that drifts. `cap_bytes` may only
sell less than the image holds, never more. `substrate` is an opaque
eligibility label plus a token interface, which is why the scheduler does
not wait on substrate proofs: a quota image, ext4 per lane, or the scratch
image either implements reserve, raise, close-commit, cancel-unprovisioned,
release-proof, and snapshot behind a named side-effect owner for every
enforced role,
and is enforcement-eligible, or it stays shadow.

A **profile** is the whole contract. A request names a profile, an owner, a
tier, and an identity; it does not name bytes. Custom bytes are how
declarations creep back in, so a lane that needs different numbers gets a
named profile in the host file, where a person can see it. Profiles needed
at minimum: small, standard, and heavy lanes; a run profile; a coordinator
profile; scratch and shared-cache profiles. A grant copies the expanded
bytes, the resolved pools, the profile name, and a hash and generation of the
config it was read from, so editing the host file never silently resizes an
existing lane. Each config load that changes the hash mints a new config
generation, recorded in the root; what a generation change does to queued
requests is specified with the algorithm, not left to drift.

Three sizing rules are fixed now, even though the numbers are not:

- **Caches are inside the disk number.** A profile whose disk covers the
  worktree while the build cache grows unbounded beside it is the current
  defect with better paperwork. Either the cache root moves inside the
  lane's bound, or it is a named component of the same grant. Shared caches
  are their own standing grants, as #2814 wrkslots-image-reservations
  already designs.
- **Tmpfs is memory.** A tmpfs writer is charged to the cgroup, so private
  temp space is part of `memory_bytes`, not a disk line.
- **Sizes come from measured peaks, then stop being estimates.** The sampler
  in "Shadow mode" states what a peak reading can and cannot prove; initial
  profiles come from those readings plus a stated margin. After that a
  profile is a contract: a lane that exceeds it fails inside its own grant
  by name, and the answer is a bigger named profile, not a p90 recalculated
  at admission. The gate's p90-of-everything need (`scripts/gate.py:3105`)
  is not inherited.

## Records: requests queue, grants hold

One state machine cannot serve a new lane, a restart, a disk delta, and a
scratch entry, so there are two record kinds. A **request** is the scheduling
unit: it queues, it is granted or refused, and it is terminal once answered
and applied. A **grant** is the custody unit: it holds components over time
and is what the sums count. Every queue entry is a request; nothing queues
except requests; all requests share one queue and contend exactly where their
enforced pools overlap, so a memory-only restart and a disk-only scratch
request never block each other, and both block a new lane only in the pool
they share with it.

A request carries: id, ledger-assigned sequence number, idempotency key,
kind, owner, project, target grant or proposed identity, profile, expanded
components by role and resolved pool, tier and reason, `queued_at`,
`queue_expires_at`, config hash and generation, state, record version, and,
a persisted commit attempt, the token id of each new
component once first minted, and, while committing, that attempt's
ledger-wide commit generation, the intended token list, and commit phase.
A grant carries: id, kind,
identity, owner, project, profile and config provenance, components by
(role, pool) with bytes, token id, and component state, a runtime
sub-record, claim and fencing fields, write-ahead intents, and a component
history naming the requests that changed each component. Timestamps are wall
UTC; ordering is the sequence number, so a clock step can delay protection
but never reorder the queue.

| Kind | Creates or targets | Enforced components | Identity and notes |
|---|---|---|---|
| `new-lane` | creates a lane grant | disk roles plus runtime | (host, project, slot type, slot, generation); create `operation_id` is the idempotency key |
| `runtime` | an existing lane grant | memory only | restart, revive, restore; disk is verified, never re-bought |
| `disk-delta` | an existing grant, one role | the delta on one pool | image or quota grow, evidence beyond allowance; one pending delta per (grant, role) |
| `run` | creates a run grant | run disk plus runtime | run id; deferrable by default; custody ends at teardown |
| `scratch` | creates a scratch grant | scratch disk only | #2940 scratch-ttl-reservations entry id, its TTL and purpose copied in |
| `shared-cache` | creates a standing grant | cache disk only | (project, cache name); service owner, no lane count |
| legacy import | creates a grant, no request | face value | never queues and never grants; below |

Evidence needs no kind of its own. The profile's evidence allowance is a
component of the lane or run grant from the start, bounded by its token's
quota; copying inside the allowance is not a scheduling event, and copying
past it is a `disk-delta` on the evidence role, queued or refused like any
other delta, with the failure itself recorded in the unsold reserve. A delta
is stored nowhere until it commits: the request holds the delta, the #2814
wrkslots-image-reservations raise makes it physical, and only then does the
grant's component bytes increase, with the request id in its history. A
queued delta therefore never inflates a sum, and a refused one changes
nothing.

A token id and a commit operation id are different identities, and a
request and one attempt at it are different again; conflating either pair
breaks exactly here. A **token id** names one component's sidecar for the
component's whole life: for a new component it is minted at the request's
first commit and stored on the request's component, not only in that
attempt's intent list, so it survives every requeue, lands on the grant
when a commit applies, and is reused by every later delta, because a raise
grows the existing sidecar rather than minting a second one beside it.
A token id is never reused for another component, and cancelling an
unprovisioned sidecar in compensation does not burn it: a later attempt of
the same request may recreate the same token where no live sidecar for it
exists. A **commit operation id**, derived from (request id, role, pool,
`commit_attempt`), names one token's part in one commit attempt and is what
`reserve` and `raise` are idempotent on. `commit_attempt` is persisted on
the request from submission and advances only in the locked transition that
returns a definitively refused attempt to `queued` (below) — never on a
crash, a retry, or an unproven close. An attempt number alone cannot order
a token's history, though: the delta that raises a token is a different
request whose attempts start again. Each transition into `committing`
therefore also takes a **commit generation** from one durable ledger-wide
counter, advanced and fsynced under the ledger lock before the committing
request is written, never reset or reused (a crash between the two wastes
a number, nothing more), and stored on the request for that attempt's whole
life. Later attempts and later requests against one token thus carry
strictly higher generations whatever their attempt numbers say. Every
`reserve`, `raise`, and `close-commit` passes request id, `commit_attempt`,
commit generation, and operation id as explicit fields; the substrate
orders by the generation field and never parses an ordering out of an id.
Replaying a crashed commit re-presents the same operation, with the
identical bytes, ceiling, and token, and is answered with its first outcome
while that generation stands open, while a later attempt presents a new
operation and can inherit neither an earlier refusal nor a success whose
token that attempt then cancelled. The substrate refuses a known operation
id carrying a different payload by name. A `raise` carries the existing
token id, those fields, and `from_bytes` and `to_bytes` — the component's
total, never a bare delta a replay could apply twice — and the substrate
refuses a `from_bytes` that is not the sidecar's current size under a
different operation id.

**Phase in the ledger does not fence a driver who is no longer looking at
it.** A caller may pause outside the ledger lock just short of a `reserve`
while a retry or the reconciler drives the same committing request, records
compensation, cancels, requeues, and completes a later attempt; asking the
ledger again first would only narrow that window, exactly as with claim
fences below. There is therefore no exclusive commit claim or lease to
expire: any number of drivers may drive one attempt, and the fence is
enforced by the substrate, where the sidecar changes. Per token the
substrate keeps one durable **commit-fence register** in its own
`commit-fences/` directory, distinct from a side-effect owner's claim
register: the highest generation presented or closed, the generation closed
through, whether the token is retired, and the current generation's
operation id, payload hash, close disposition, and outcome tombstone. The
check and the token change are one critical section under the image
admission lock:

- A `reserve` or `raise` for a retired token, below the highest generation,
  or at or below the closed-through generation is refused by name as
  superseded or closed and changes nothing, whether or not any operation
  tombstone or sidecar still exists. At the open highest generation, the
  exact operation and payload returns or completes its recorded outcome and
  a different operation or payload refuses by name. Above it, the register
  first durably records the new highest generation, operation, and payload;
  the sidecar a success writes or grows cites generation and operation, and
  the outcome tombstone — success or definitive refusal — is fsynced before
  the answer, so a crash before the answer is recovered by replaying that
  exact operation against register and sidecar, never by applying it twice.
- `close-commit` closes one token's generation, below. Below the highest
  generation, or for a retired token, it is superseded and changes nothing,
  so a stale driver cannot cancel a later attempt's sidecar. At or above
  it — above, where that token was never presented — it records the
  generation as highest and closed through, with its operation and the
  intent's disposition,
  and in the same locking either cancels a new token's unprovisioned
  sidecar on proof no storage was created (no sidecar and no storage naming
  the token is that proof; provisioned or unverifiable proves nothing and
  is not deleted) or leaves an existing token's sidecar exactly as it
  stands, never resized or removed. Replaying the same generation,
  operation, and disposition completes or returns that close, so a crash
  between fence and cancel is resumable; a different operation or
  disposition refuses by name.
- `cancel-unprovisioned` and `release-proof`, which end a grant token
  rather than one attempt, retire the register in the same locking as the
  proven sidecar removal, and only on that proof. No generation, however
  high, recreates a retired token.

Operation tombstones may then be compacted once a later generation, a
close, or retirement supersedes them, never by age while they are the open
latest, because the register and not the tombstone is what answers a stale
driver. The register itself never expires: a paused driver has no stated
bound, so compaction may change its representation only by preserving every
token's highest and closed-through generations and retirement. Ledger
transitions complete the pair: applying, entering `compensating`, and
requeueing each compare-and-swap on (state, `commit_attempt`, commit
generation, phase) under the ledger lock, not on the phase a driver
remembers. A compare-and-swap loser performs no substrate operation on the
authority of the tuple it lost and answers only from the record it re-reads;
where
that record is the same attempt now `compensating`, it may help close that
exact generation, and where it is applied, requeued, or a later attempt, it
drives only what the durable record now names, under the ordinary pass
rules.

Quotas count granted and committing bytes per owner and pool, plus lane count
for lane grants only; run, scratch, and cache grants spend bytes but not lane
count, and a standing cache spends its service owner's quota, not a
coordinator's. A delta spends its target grant's owner's quota, whoever
asked. Legacy grants spend quota at face value, so importing a full host
does not also hand out a fresh quota.

States:

    request: queued -> committing -> applied          (terminal, archived)
                 |          |
                 +-> refused / cancelled / expired     (terminal, archived)
    grant:   granted -> provisioning -> active -> releasing -> released
                 |            |            |
                 +-> cancelled+-> orphaned +-> orphaned
    runtime: none -> reserved -> launching -> attached -> none

`committing` exists only for requests with an enforced disk component, and
its bytes count in every sum from the moment it is written. A memory-only
request commits inside the ledger lock and is never observed committing.
Shadow components have no request state at all (below): a request's
scheduling pools are its enforced pools, a request with none is a shadow
observation rather than a queue entry, and forced shadow occupancy is recorded
as shadow components on a grant, excluded from every enforced sum and quota.

Legacy import is an operator command, not a request: it inventories existing
lanes, sidecars, and caches and writes grants at face value — caps as
configured, caches as measured, unknown bytes named and counted at the
larger of cap and referenced, never zero. A sidecar imported as a grant
component leaves the pool's encumbrances in the same snapshot generation, so
nothing is counted twice or dropped between the two sums. If the imported sum
exceeds a pool, the pool is over budget and grants nothing new until it
drains; the status says so instead of fabricating a fit. A running legacy lane
imports a runtime component at its configured cap, or at measured cgroup usage
plus the stated margin where it has none, so enforced memory never starts by
ignoring the lanes already there; it takes real caps only at its next restart.
Counting it is not bounding it, though: an uncapped legacy runtime is inside
the budget arithmetic at face value and outside the deterministic ceiling
guarantee (below) until that restart or its drain, and status names every
such component so the exclusion is visible rather than implied.

## Disk authority: tokens, encumbrances, reconciliation

For an enforced image, #2814 wrkslots-image-reservations is the authority and
this ledger is a client of it. The interface #2814
wrkslots-image-reservations must expose, each operation under its own image
admission lock and idempotent on a caller-supplied operation id, is:
`snapshot` (N, metadata reserve, encumbrances by class and by item identity,
token list with each token's provisioned or unprovisioned state, image
identity and a generation that advances on every authoritative sum,
attestation time), `reserve` and `raise` (check the token's commit fence,
then write or grow the sidecar under a caller-supplied ceiling, below, or
refuse with the authoritative sum; either outcome returns the post-operation
snapshot), `close-commit` (close one token's commit generation and, for a
new token, cancel its unprovisioned sidecar on the same proof, above),
`cancel-unprovisioned` (remove a grant token only on proof no subvolume was
created, retiring its fence), and `release-proof` (subvolume deleted, qgroup
gone from or zero in sysfs, sidecar removed and fence retired). On an
enforced pool, #2814 wrkslots-image-reservations refuses a tokenless create,
raise, or grow of a reservation; growing the image itself stays an owner
operation that raises N. Ext4 per lane or the scratch image becomes eligible
by implementing the same six operations, commit-fence registers included,
with
its own proofs, not by resembling a qgroup, and only behind a named
side-effect owner implementing the fence protocol below.

**Encumbrances** are everything in the #2814
wrkslots-image-reservations sum that is not a ledger token: unnamed qgroups
including the top-level tree at `max(referenced, limit)`, deleting and stale
qgroups until returned, and sidecars not yet imported or not ledger-owned.
They enter this ledger as one snapshot record per pool in `pools/`, refreshed
outside the ledger lock and compare-and-swapped in only if its generation is
newer. Sellable disk is `min(cap, N) - metadata reserve - encumbrances -
unsold reserve`, and `free` subtracts granted and committing components from
that. Eligibility requires every unnamed writable qgroup to carry a limit, so
counting it at `max(referenced, limit)` bounds its growth in advance; an
uncapped writable unnamed qgroup, an unreadable sysfs, or a snapshot older
than 15 minutes that cannot be refreshed pauses that pool by name. A queue
answer computed from a snapshot names its attestation time, because it is an
estimate; a commit never is.

**Commit** is where the two sums meet, and it is the only place they have to:

1. In the ledger lock, the pass selects a request, takes the next commit
   generation from the durable counter above, writes it `committing`
   in phase `acquiring` with its intended token list, and fsyncs. Each
   entry names the commit operation id derived from (request id, role,
   pool, the request's persisted `commit_attempt`), the attempt and commit
   generation explicitly, the target grant, whether its token is new or
   existing, and the ceiling of step 2; a new component also names its
   token id, minted and stored on the request's component at the first
   attempt and reused unchanged at every later one, while a delta names
   its component's existing token id with `from_bytes` and `to_bytes`. This
   attempt's bytes, ceiling, generation, and token list are then fixed: a
   replay presents them exactly, and only a new attempt may be selected
   against new numbers.
   From here its disk and memory bytes count in every budget sum and, for
   memory, in full in headroom (below), so no concurrent pass can sell
   them either way.
2. Outside the lock, in canonical pool order, `reserve` or `raise` each
   token, **passing the ledger's ceiling into the authoritative operation**:
   `ledger_ceiling_bytes = min(cap_bytes, N) - unsold_reserve_bytes`, from
   the snapshot selection used, with `unsold_reserve_bytes` named separately.
   This is the step a first sketch omitted, and without it the two sums do
   not meet at all: #2814 wrkslots-image-reservations judging only its own
   sum against N would let encumbrance drift since the snapshot spend the
   headroom between `cap_bytes` and N, or the unsold reserve itself, and
   answer a sidecar this ledger had already promised nobody. Under its own
   lock the substrate recomputes its full current sum — every token
   including this one at its new size, current encumbrances, current
   metadata reserve, extent attestation included (below) — and refuses
   unless that sum is at most `min(ledger_ceiling_bytes, current N -
   unsold_reserve_bytes)`, so a shrunk image cannot be committed against a
   stale N either, and a pool already over its ceiling refuses every
   positive operation until it drains. The commit fence is checked first,
   in that same locking: a superseded, closed, or retired refusal is not a
   commit refusal for step 4 and starts no compensation — the driver stops
   driving that tuple, re-reads the request, and proceeds only as the
   compare-and-swap rule above allows; a record still naming that tuple in
   `acquiring` is a ledger-substrate mismatch no sanctioned path produces,
   so the request stays committing and counting, its pool pauses by name,
   and no driver retries it into a spin. Another process committing against
   the same image serializes there, not here.
3. All tokens held: retake the ledger lock, install each returned snapshot
   if its generation is newer, compare-and-swap the request on
   (`committing`, attempt, commit generation, `acquiring`) to `applied` —
   a loser writes no grant and answers no GRANT from memory —
   write or update the grant — a new component gains its token id, a delta's
   component keeps the token id it had and gains bytes and a history entry
   naming request and operation — fsync, and only then answer GRANT. An
   answered grant therefore already owns its sidecars; provisioning can
   still fail mechanically, but never for want of bytes.
4. Any token definitively refused — encumbrance drift against the ceiling,
   a direct owner operation, a paused image, never a fence refusal: before
   compensating anything, retake the ledger lock and compare-and-swap on
   (`committing`, attempt, commit generation, `acquiring`) to record the
   refusal and phase `compensating`, fsynced, installing the authoritative
   snapshot the refusal carried. A loser closes nothing on its own
   authority; it re-reads, and only the same tuple now `compensating` lets
   it help below. Only then, outside the lock, `close-commit` **every**
   token in the intent list at that generation, in canonical pool order —
   taken, refused, and never presented alike, a new token cancelled where
   its sidecar stands and an existing one retained. The tokens already
   taken are deliberately not the close set, because no driver can know
   that set while another is paused short of a `reserve`: for each token
   the image lock serialises the two, so either the paused `reserve` lands
   first and the close cancels the sidecar it just wrote, or the close
   lands first and the fence refuses the `reserve` whenever it resumes.
   That ordering is load-bearing: a crash before the phase is durable has
   closed nothing, so replaying the attempt meets the same outcomes, and a
   crash after it resumes compensation, re-presents no positive operation
   itself, and needs no cooperation from a driver who still might. Once
   every token carries an exact-generation close proof — a superseded
   close is no proof — one locked compare-and-swap on (`committing`,
   attempt, commit generation, `compensating`) returns the request to
   `queued` with the refusal as its blocking reason, clears the intent
   list and generation, keeps each new component's token id, and advances
   `commit_attempt`, so the next selection is a new attempt at a higher
   generation against new numbers under new operation ids and the same
   tokens. A grown sidecar is never cancelled, and never needs to be: a
   `disk-delta` is one role on one pool, so its raise is the only disk
   operation in its commit and either happened or did not, and closing its
   existing token after a proven refusal requeues and advances the attempt
   the same way, with the fence, not the refusal tombstone, answering a
   paused driver who re-presents that raise after a later attempt.
   Nothing was answered, so nothing is revoked. A close that cannot be
   proven leaves the request committing in `compensating`, counting and
   still at the same attempt and generation, for the reconciler; it is
   never dropped and never requeued on hope.
5. A crash anywhere leaves a committing request with its intent list,
   attempt, commit generation, and phase, and a merely paused driver looks
   no different. A retry under the same idempotency key, or the reconciler,
   may therefore drive that attempt forward while the original caller is
   still alive, and no other: in `acquiring`, query each token, re-present
   the missing operations exactly, and finish at step 3, or meet a refusal
   and finish at step 4; in `compensating`, prove the closes and finish at
   step 4. Whichever driver loses a fence check or a compare-and-swap stops
   as above. Committing has no expiry that deletes it; age only raises its
   report.

One request commits at a time **per pass**, which is a statement about a
pass's serialisation, not a global lock and not a cap of one grant per
pass. Concurrent passes each have at most one request committing: the
ledger lock serialises selecting it and writing it `committing`, so each
pass's disk and memory bytes are durable and counted before the lock
drops, and a pool's image admission lock serialises the tokens of passes
that meet on one image. It is not a claim on the request either: a retry or
the reconciler may drive the same committing attempt concurrently, under
the commit fence and compare-and-swaps above. The loop that commits several
in one pass, and
what it recomputes between them, is defined with the algorithm below.

**Reconciliation** per pool is exact, and every mismatch has one outcome:
token and grant component agree on id, bytes, and image identity, the normal
case; a sidecar with no grant and no committing intent is an encumbrance and
an orphan report, never a deletion; a committing intent with a token is
driven forward as above, a commit fence that refuses the tuple the ledger
still names in `acquiring` pausing the pool as above; an active component
whose sidecar is missing is
unverifiable, keeps counting at face value, and pauses its pool; a bytes
mismatch counts the larger number in both sums and pauses the pool; an image
identity mismatch pauses the pool and grants nothing until a person says
which image this is. Disk release is tied to the same authority: a component
leaves `releasing` only on `release-proof`, so a deleting qgroup counts in
this ledger exactly as long as it counts in #2814
wrkslots-image-reservations, and no timer here can re-sell bytes the image
has not returned.

**Extent freshness.** The allocated-extent check — extent flags, not
`st_blocks` alone, still covering `[0, N)` — runs inside #2814
wrkslots-image-reservations under the image lock at every `reserve` and
`raise`, uncached, and again at provisioning and at every image ensure. It
is never ledger in-lock work and never a cached attestation a commit trusts.
The remaining time-of-check gap is named rather than closed on paper:
sanctioned paths mount `nodiscard`, disable loop-queue discard, and refuse
trim outside a shrink, so nothing sanctioned can punch the image between
check and write; a deliberate same-uid hole-punch is an outside-writer act
the next ensure detects, at which point the pool pauses and the grant is
reported unverifiable, not quietly honoured.

## The algorithm

Every decision is one scheduling pass, run opportunistically on submit,
release, cancel, renew, status, and reconcile. There is no daemon; a caller
that waits re-runs the pass on a bounded poll, and a release grants queued
requests in the same pass that frees the bytes, so a freed pool is never left
idle beside a fitting queue. Snapshot refresh for enforced disk pools the
queue touches happens before the lock; selection happens in the lock; token
commit happens after it, per the protocol above.

**The pass is a loop, and one iteration commits at most one request.** That
reconciles committing one at a time per pass — a concurrent pass may have
its own request committing meanwhile, counted in full below — with
granting every admissible backfill request: serially, recomputing
between grants, never from one stale
selection. A pass is one epoch, bounded at its first locking to the
sequence numbers then present — a request submitted while the lock is dropped
for a disk commit belongs to its own submitter's pass, so arrivals cannot
extend an epoch forever — and it remembers, for the epoch only, the requests
whose commit was refused or left unproven. Each iteration, under
`ledger.lock`:

1. **Void other-boot runtime first.** Every runtime component — reserved,
   launching, attached, or held for provisioning — whose boot id is not the
   current one returns to none, fsynced, before any sum is computed and
   before any replacement runtime is admitted; disk components are untouched.
   This is every pass, not reconciler work: the first pass after a reboot is
   usually a restore asking for runtime, and it must not sum, or queue
   behind, scopes a reboot already disproved, nor wait for a timer. The
   reconciler reports the same transition and resolves what the reboot left
   orphaned; it is never the only thing that performs it.
2. Settle the queue (the config-generation sweep and queue expiry below),
   then recompute everything from durable records and the installed
   snapshots: sums, free bytes, quotas, protection eligibility, and memory
   headroom re-read in-lock. Nothing is carried across iterations except the
   epoch cutoff and attempted set, so a concurrent pass's grant, an installed
   snapshot, or a release that landed while the lock was dropped is simply
   what the next iteration sees.
3. Select at most one request, in the order "Fairness" defines: walk
   protection-eligible requests by sequence number, accumulating the
   protected set, and stop at the first admissible one that overlaps no
   protected request and was not attempted this epoch; if the walk completes
   with none, the protected set is final for this iteration and the first
   admissible backfill request in effective-time order is selected. A request
   attempted this epoch is never re-selected in it; if it is otherwise
   protection-eligible it is treated as blocked and protected, so its surplus
   is held rather than re-sold to the backfill behind it.
4. No selection ends the epoch. A memory-only selection applies inside the
   lock and the loop recomputes without dropping it — no foreign work is
   involved. A disk selection is written `committing`, the lock drops, tokens
   commit per the protocol above, and the lock is retaken to install the
   returned snapshots and record exactly one outcome: `applied`, back to
   `queued` at the next attempt on a proven refusal, or still
   `committing` and counting on an unproven close. Where a concurrent
   driver recorded it first, the fence or compare-and-swap loser records
   nothing and takes the outcome from the re-read record. All but an applied
   outcome join the attempted set — a new attempt is never a same-epoch
   retry, whoever requeued it — and the loop
   recomputes under that same locking: an answered refusal's snapshot may
   pause a pool or shrink its free bytes, and disjoint or still-fitting
   requests grant against the new numbers in the same epoch.

Every iteration applies one request, attempts one, or ends the epoch, and the
cutoff makes the queue it can touch finite, so the loop terminates and drift
cannot spin it. A crash loses only the epoch's memory; durable records are
exactly as the last completed iteration left them.

For each enforced pool, `free = sellable - sum(committing and granted
components)`. Memory sellable is `budget - unlaned reserve`; disk sellable
is defined above and can be negative. Granted-but-unclaimed, provisioning,
active, orphaned, and releasing components all count at face value until
their release is proven. Queued requests hold nothing. Unknown bytes refuse:
a record whose size cannot be read is corrupt, not a zero. An over-budget
pool — legacy import, a shrunk budget or cap, encumbrance growth — grants no
positive component until it drains to sellable; existing grants are never
revoked to restore an invariant on paper.

Settling the queue, step 2 of each iteration, is against the current config
generation. A
queued request whose profile, project, role, or pool no longer exists, whose
bytes now exceed a whole pool or its owner's whole quota, or whose pool left
enforcement is transitioned to `refused` in the lock, naming the generation
and the changed key, archived, and audited; that persisted transition, not a
hope that a caller re-reads config, is the config-change refusal mechanism. A
request that merely no longer fits yet stays queued at its copied bytes.
Queue-expired requests (below) expire in the same sweep.

A request is **admissible** when all of the following hold, and the answer
names each condition that failed:

1. **Budget, per enforced pool.** Requested bytes at most free bytes in every
   pool it draws on, disk and memory together, and no touched pool paused or
   over budget. This is the deterministic condition.
2. **Headroom, memory only.** `requested <= MemAvailable - unallocated -
   unused unlaned reserve - floor_bytes`. `unallocated` has two terms,
   because a committing request's grant does not exist until its disk
   commit applies and a sum over granted runtime alone would miss exactly
   the bytes a concurrent pass has promised: the memory bytes of every
   committing request, in full, in either commit phase — no cgroup exists
   to read, and disk progress says nothing about memory — plus, over
   granted runtime components, `max(0, granted - cgroup memory.current)`,
   clamped per component, never in aggregate (reserved, launching,
   held for provisioning, or unreadable counts in full). The candidate
   itself is queued when it is judged, so it is in neither term; the
   moment it is written `committing`, in the same locking, every later
   selection subtracts it. Two passes reading one `MemAvailable`
   therefore cannot both spend it, however their disk commits interleave.
   The clamp is load-bearing: an uncapped legacy lane can
   read well past its imported face value, and an unclamped negative term
   would *add* its excess to everyone else's headroom, selling bytes the
   excess is already using. Clamped, that lane contributes zero unallocated
   and its excess is visible only where it belongs, already gone from
   `MemAvailable`. Unused unlaned reserve is
   `max(0, reserve - unlaned slice memory.current)`, the full reserve when
   that slice is unreadable: bytes already used by unlaned work have already
   left `MemAvailable`, and the unused remainder must still be there when
   unlaned work grows, or outside pressure spends the unlaned guarantee
   first. Subtracting both is the fix for the dagrun double-count
   (`py/dagrun/admission.py:683`). Headroom is read in-lock, can only delay a
   grant, and is never the reason a sum invariant holds. A fully allocated
   disk pool has no headroom condition; a pool that is not fully allocated is
   not enforcement-eligible, so its headroom is a shadow observation.
3. **Quota.** The owner's granted and committing totals, plus protected
   reservations of the same owner (below), plus this request stay within the
   owner's per-pool quota and lane count.
4. **Protection.** The request consumes no protected surplus (below).

Answers:

- **GRANT** when admissible and committed. The grant is durable, tokens
  included, before the answer is returned.
- **QUEUE** when the request could fit a drained, unpaused pool and quota but
  not now. The answer carries position, blocking pools and reasons (budget,
  headroom, quota, paused, over budget, protection), shortfall per pool,
  snapshot attestation times, the grants and protected requests ahead of it,
  and `queue_expires_at`.
- **REFUSE** when it can never fit or cannot be understood: larger than a
  pool's ceiling before encumbrances and current grants (`min(cap, N) -
  metadata - unsold`, or memory sellable) or the owner's whole quota, unknown
  profile,
  project, role, or pool, malformed config, corrupt live record, protocol
  mismatch, a duplicate identity carrying a different request, a second
  pending delta for one (grant, role), or an enforcement request against a
  shadow-only pool. Refusals persist as terminal requests, archived with the
  numbers, never as grants.

Every answer is JSON first and prose second, so callers never parse text:

```json
{"decision": "queue", "request_id": "...", "position": 3,
 "pools": {"memory": {"requested": 0, "free": 0, "shortfall": 0},
           "project-a-image": {"requested": 0, "free": 0, "shortfall": 0,
                               "snapshot_at": "..."}},
 "blocked_by": ["memory.budget"], "ahead": ["<request-id>"],
 "protected": false, "queue_expires_at": "..."}
```

**Queued requests are leased, not immortal.** Every queued request carries
`queue_expires_at`, six hours out by default. `--wait SECONDS` polls the pass
and renews the lease when it runs low; on timeout it cancels by default, and
keeps the request queued only when the caller says so explicitly, still under
the lease. A detached coordinator renews by request id; renewal extends the
expiry and never touches `queued_at` or the sequence number, so keeping a
place and earning age are the same act, and an abandoned request — a dead
coordinator, a timed-out caller who walked away — expires, drops any
protection, and stops blocking anyone within one lease period. Nothing waits
forever by default, and no wait is exempt from its timeout the way gate
deferral and memory waits are today (`scripts/gate.py:4793`).

### Who requests what

- **New lane:** `new-lane`, disk and runtime together, before provisioning
  and before the wrkslots create lock, revalidated inside it (above), grant
  id stored in the journal and active record. `register`,
  `import-existing`, and cache-root creation take the same path or remain
  named bypasses; `grow` is a `disk-delta`, never a silent ceiling raise
  (`py/wrkslots/slotimage.py:2074`).
- **Existing lane, restart or revive:** a `runtime` request. Agentctl
  preflight asks before creating the agent record or pane, so refusal
  surfaces to the caller rather than inside a pane
  (`rs/agentctl/src/subagents.rs:12379`); `wrkslots run` is the backstop
  choke point that verifies an active grant and derives slice properties
  from it before placing any process (`py/wrkslots/imagecmd.py:2576`). Extra
  runs join the lane grant; they never duplicate it.
- **Gate inside a lane or run grant:** no new host grant. The grant's caps
  already bound it; the gate keeps count and exclusivity, drops the host
  memory floor check, and names the grant when a declared need exceeds the
  lane's work slice. Dagrun inside a grant is handed `--max-mem` from the
  grant and does not use its own admission, so nothing double-reserves.
- **Unlaned legacy work:** no lane grant, but a real slice. Gates with no
  grant, and agentctl's unslotted and headless launches, are placed in scopes
  under one canonical unlaned slice capped at the reserve (below). This
  partition is what avoids making gate count and lane memory atomic across
  two schedulers, and its size is the explicit price of legacy paths.
- **Scheduled and validation runs, scratch, shared caches:** `run`,
  `scratch`, and `shared-cache` requests; runs are deferrable by default and
  released at teardown.

## Fairness, backfill, and starvation

Strict FIFO on a vector gives head-of-line blocking by one huge lane;
unbounded backfill starves that lane forever. Lease durations are unknown,
so backfill against estimated end times, the cluster-scheduler classic, is
not available. The policy is bounded priority plus aged protection, every
constant is host configuration with a stated default, and the pass order
below is the policy — protection is decided before priority is consulted,
because a protection rule stated against "a later request" is no rule at
all when a tier credit can sort a fresh urgent request ahead of the
protected one.

- **Tiers are time credits, not ranks, and they order backfill only.**
  Effective time is `queued_at` minus the tier credit: urgent 4 hours, normal
  zero, deferrable minus 2 hours, by default; ties break by sequence number.
  Priority can move a request forward by at most its credit, which is the
  defect in the gate's tier blocking (`scripts/gate.py:4039`) removed, but it
  buys nothing against protection. Urgent requires a reason string, recorded
  in the request and the audit log, as owner priority does today.
- **Protection eligibility.** A queued request is eligible when it has been
  queued at least 30 minutes by default, it is quota-clear, every pool it
  touches is unpaused and not over budget, and it is not
  `blocked-by-permanent` (below) — a request no release can satisfy must not
  idle surplus while it waits for a person. Quota-blocked means quota-blocked at all, including
  quota-plus-budget: such a request is never protected and never restrains
  anyone, and if its owner's holdings later clear, its age is already earned
  and it becomes eligible in that pass. A request touching a paused or
  unverifiable pool is likewise ineligible while the pause lasts, so a stuck
  image cannot protect bytes in disjoint pools. Headroom-blocked requests
  are eligible: their budget bytes are exactly what protection must hold.
- **The protected set, decided first.** A pass walks eligible requests by
  sequence number alone — oldest means smallest sequence number, assigned
  in-lock at submission, never effective time and never renewal time. A
  request overlapping any pool of an already protected request is skipped
  for this iteration; a request that meets budget, headroom, and quota —
  quota already counting any disjoint protected request of the same owner —
  is the iteration's selection, and the walk stops there, to be recomputed
  against that grant in the next iteration; any other becomes protected. The
  set is therefore pairwise pool-disjoint, at most one protected request per
  pool, recomputed from durable records every iteration
  rather than stored as a flag that can go stale. In practice every lane
  request touches memory, so lanes protect one at a time, while a disk-only
  scratch request and a memory-only restart can protect simultaneously.
  Protecting every aged request at once would partition pools into unusable
  fragments; protecting one globally would let a stuck pool idle the host.
- **Protection restrains every other request, whatever its sort.** Once P is
  protected, no other request — urgent, older backfill, same owner, any kind —
  grants unless, in every pool P touches, its bytes are at most
  `max(0, free - P's need)`, its memory bytes are additionally at most
  `max(0, headroom - P's memory need)`, and it does not spend owner quota or
  lane count P needs. P's need counts against its owner's quota for everyone
  else, so a protected request cannot be made quota-blocked behind its own
  protection. Freed bytes and freed headroom therefore accumulate toward P
  instead of being re-sold, and a fresh urgent request with a 4-hour credit
  backfills only true surplus. The mechanism has precedent in the gate's
  deferral bypass (`scripts/gate.py:4015`); deciding protection first, and
  binding every other request to it, is what that bypass lacks.
- **Backfill.** Once an iteration's protection walk selects nothing, that
  iteration selects the first admissible remaining request in effective-time
  order, skipping blocked ones. Granting every admissible backfill request
  is the loop doing this repeatedly, one commit per iteration, each
  recomputed in full against the grants, refusals, and snapshots before it.
- **Per-owner quotas.** An owner is the requesting coordinator or service,
  required on every request. A request larger than the owner's whole quota
  refuses; one blocked by its owner's current holdings queues unprotected and
  blocks no one. Urgent tier does not raise a quota.
- **No preemption.** A granted component is never taken back to satisfy a
  queue, urgent included. Reclaim (below) is a separate, explicit,
  custody-checked operation, never a side effect of admission.

Starvation is then bounded by construction for a request meeting the
assumptions below, stated instead of smuggled, and stated
temporally, because "eventually covers" satisfied at some earlier pass —
before the request aged into protection, or while a pool was paused —
proves nothing at all. Becoming protected is not itself promised: a
request its owner's quota blocks, one touching a paused or over-budget
pool, and a `blocked-by-permanent` one are ineligible by the rules above
and may stay so for as long as those conditions last, however faithfully
its lease is renewed. So the model must assume that much explicitly, and
not only the period after protection. The request's lease keeps being
renewed and passes keep running; from some point it is continuously
eligible — aged, quota-clear, its pools unpaused and not over budget, not
`blocked-by-permanent` — and each of the finitely many older requests
overlapping it has by then granted, left the queue, or stays ineligible
thereafter, so no older request can later take or retake its protection
and no arrival, all of which carry a larger sequence number, ever can.
It then grants or is protected at the next pass that walks it. From
protection: sellable bytes persistently cover its need plus whatever
never releases, not shrinking back below that line; enough granted
components release or reach a reclaim rung, and released bytes stay
released so protection can accumulate them; and the joint condition — a
pass running, budget free, physical headroom covering its memory need,
and each disk substrate available with an authoritative sum that admits
the commit, all at once — recurs, since each conjunct recurring
separately need never coincide and encumbrance drift at every such pass
could refuse every attempt. Its wait is then the time to that
stabilisation, plus the time for enough holders to release and headroom
to clear, and no arrival after protection can extend it. A renewed
request outside those assumptions has no eventual outcome to claim: it
stays queued naming its blocker, neither granted nor refused nor expired
out from under its renewals, until a person or a holder changes the
condition. Where the assumptions fail, the queue answer says which one: orphaned, legacy, or otherwise
never-reclaimable bytes are reported as a named line per pool, a request
whose need exceeds sellable minus never-reclaimable is flagged
`blocked-by-permanent` rather than promised eventual service, and a
headroom-blocked protected request names the outside pressure as its blocker
while disjoint pools keep granting around it. Utilization is the price, paid
openly: protected surplus and protected headroom sit idle, bounded by one
request per pool.

## Claims, expiry, and recovery

A grant id is a UUID minted by the ledger. Uniqueness is enforced in-lock on
(host, canonical project identity, slot type, slot, generation) for lane
grants; slot names are never reused within a project and generation fences
incarnations (`py/wrkslots/cli.py:52254`, `py/wrkslots/cli.py:56837`).
Ordinary owner transfer does not bump generation, so the grant transfers with
the slot and records the new owner; rename, reopen, and supersede bump it
(`py/wrkslots/cli.py:58749`), and a generation bump without a matching grant
transfer orphans the old grant by name rather than guessing. The create
`operation_id` is the idempotency key, not the lease key: a retried create
with the same operation id returns the same grant.

**No side effect without a claim.** Every transition that precedes a side
effect outside the ledger — provisioning a subvolume, creating a scope,
deleting storage — begins with a mandatory compare-and-swap in the ledger
lock: expected state and record version in, a fencing generation and claim id
out, and the write-ahead intent persisted and fsynced before the lock drops.
The intent names everything recovery will need to find or disprove the side
effect: operation id, token ids, intended subvolume and bind paths, canonical
slice, deterministic scope unit name carrying the grant and incarnation ids,
a random incarnation id, boot id, the claim deadline, and the side-effect
owner below. A claim covers a named set of components, with a fencing
generation per component, all under one owner; a grant whose components
span owners takes one claim and one local record per owner, so no journal
ever names another owner's component. There is no path on which a scope
or subvolume exists that no durable record predicted.

**The fence is enforced where the side effect happens, not only where the
claim was issued.** A generation bumped in the ledger stops nothing by
itself: a stale caller paused just short of creating a subvolume or scope,
resuming after its intent was proven absent and a new claim issued, would
create the very thing the proof disproved, and asking the ledger again
immediately beforehand only narrows that window — the caller can pause
between the answer and the syscall, and no-nesting forbids holding
`ledger.lock` across either. So each component has one named
**side-effect owner**: the tool that performs every creation and deletion
of it, recorded in the pool's config for its role and copied into the
intent, keeping
per (grant, component) a durable fence register in its own pinned state
root's `fences/` directory and a side-effect lock in `locks/`. Wrkslots
owns lane disk and the run, evidence, and cache storage and slotted
runtime scopes it creates; the #2940 scratch-ttl-reservations tool owns
scratch entries, TTL expiry and reclaim deletions included; a standalone
cache service owns its cache. The ledger never writes another tool's
registers — it calls the owner's fence-install and proof operation
outside its lock — and a role whose config names no single owner, or whose
storage sanctioned writers create or delete directly, is not
enforcement-eligible however ready its token substrate is; implementing
this protocol is part of eligibility, beside the six token operations.
The token substrate may be a different program from the owner, in which
case its image admission lock sits inside the component lock. Every
durable local record is a side effect under this rule, not a prelude to
one: the wrkslots journal and launch record, a scratch entry, a cache's
standing record, an adoption or deletion record. The check and the act
are one critical section:

- **Superseding a claim** is three steps, in order. The ledger
  compare-and-swaps the expired claim to a fencing state and bumps every
  named component's generation, issuing no new claim yet. Outside the
  ledger lock, the owner's fence installer takes those components'
  side-effect locks in canonical order — and, for disk, the image
  admission locks inside them, also canonical — writes each bumped
  generation into its register if it is higher, fsyncs files and
  directory, and only then, still holding those locks, proves the old
  side effects absent or finds them for adoption. Absence is of the act
  the intent names, all of it: for a creation, no local record, no
  storage or scope, any token still unprovisioned; for a deletion, no
  deletion record and the object still present as the intent left it.
  An exact journal, entry, or standing record for this
  grant, tokens, identity, and paths is found for adoption, never treated
  as absence and never left to conflict with the replacement; a
  conflicting or unverifiable record or object issues no new claim and
  leaves the grant orphaned or its pool paused, by name. An absent or
  exact proof goes back to the ledger, which only now issues a new claim,
  at the bumped generations.
- **Recording, creating, or deleting** takes the same locks in the same
  order — the surface's create lock first where one is held, then
  components canonical, then images canonical; the fence installer takes
  no create lock, so the order has no cycle — checks every register
  before raising any, and refuses the whole act by name if the claim is
  below any of them. Otherwise it raises the registers and holds the
  component locks through the act itself: the journal, entry, standing,
  launch, adoption, or deletion record fsynced, the subvolume or scratch
  or cache creation under the image lock, the scope creation call, the
  deletion. Acts are fenced one by one, so a claim superseded after its
  journal is refused at the creation, and the replacement adopts the
  journal above rather than colliding with it. A runtime claim also
  re-checks the boot id inside that lock, so an intent retried after a
  reboot creates nothing.

Either the stale caller holds the component locks first, in which case its
record or side effect completes before the fence can be installed and the
proof finds it, or the fence lands first and the stale caller is refused
before it writes or acts. There is no interleaving in which absence is
proven and the stale journal or creation still happens, and none in which
a stale journal blocks a replacement unnamed. A fence refusal performs no
side effect and changes no ledger state; the caller drops its locks and
reports a generation the ledger already superseded.

The incarnation id is one random value shared by the grant intent, the #2814
wrkslots-image-reservations sidecar, and its write-ahead launch record. Order
is ledger intent first, then the wrkslots launch record — written after
placement is computed and before any scope join, citing the claim and fencing
generation — then the scope, the last two inside the component side-effect
lock above, after the fence check. A launch record whose claim the ledger does not
know, or an intent with no launch record past its deadline, is a reconciler
finding that pauses the grant, never a state either side papers over.

- **Granted** carries a claim deadline (15 minutes by default). Nothing has
  been provisioned and the tokens prove it, so an unclaimed grant releases
  through `cancel-unprovisioned` and the next pass re-sells the bytes.
- **Provisioning** is claimed, with a deadline the operation renews by
  heartbeat under its fencing generation, two hours per renewal by default.
  The runtime component granted with a new lane or run is held for the whole
  provisioning, at face value in the memory sum, with no separate attach
  clock running: a slow image or checkout cannot expire the memory out from
  under the disk it is stranding. Its 15-minute attach deadline starts at
  `provisioned_at`. A caller that wants disk now and memory later asks for
  that explicitly and queues for runtime like a restart. Provisioning expiry
  without heartbeat does not release disk: storage may half-exist, the grant
  orphans counting its bytes, and the reconciler resolves it against the
  wrkslots journal, which already retains interrupted creates
  (`py/wrkslots/cli.py:56404`); runtime returns to none only once the intent
  proves no scope was ever claimed.
- **Active disk** has no expiry of its own. Lane heartbeat TTL and its warn,
  alarm, stop, teardown ladder stay wrkslots policy
  (`py/wrkslots/cli.py:35252`, #1293 wrkslots-ttl-escalation-teardown); the
  ledger learns of teardown as a release that completes only on
  `release-proof`. An orphaned or unverifiable disk grant pauses its pool
  where the table above says so and is reported in every status until a person
  or a custody-proven reclaim resolves it. It is never auto-deleted, at any
  age.
- **Runtime reserved** but unclaimed expires in 15 minutes by default, the
  held-for-provisioning case above excepted, so a failed launch that never
  began holds no memory. **Launching** never expires
  into the sum: a crash after scope creation but before the attachment record
  is exactly the case the intent exists for, so the reconciler looks up the
  deterministic unit, adopts it when the incarnation id matches, and releases
  the runtime only on proof the unit and cgroup are absent or empty, or the
  boot changed. Past its deadline an unproven launching component is reported
  and keeps counting; it is never re-sold while a scope may live.
  **Attached** records boot id, scope unit, systemd invocation id, and cgroup
  path, the incarnation identity wrkslots already models
  (`py/wrkslots/cli.py:1919`); a unit name or pid alone is never identity, and
  process identity (`py/wrkslots/cli.py:1898`) is liveness evidence, not the
  lease key. Runtime releases only when the scope is proven absent or empty,
  not when the harness dies, because background children can retain it.
- **Reboot** is detected by boot id. Runtime components from another boot are
  void by construction — the one proof of absence a reboot gives for free —
  and the first step of every pass returns them to none, above, before any
  sum or replacement; disk is untouched; restore re-requests runtime per
  lane, in queue order, instead of reviving everything at once and discovering
  the sum afterwards.
- **Crash of the ledger or a caller** needs no special case beyond the above:
  the flock dies with the process, records are whole-file atomic renames,
  committing requests and claimed intents are the recovery state, and every
  transition is idempotent under its ids and fencing generation.

The reconciler is a ledger subcommand, run by a user timer and safe to run by
hand: it compares requests and grants against pool snapshots, wrkslots active,
archive, journal, sidecar, and launch-record state, scratch and
standalone-cache owner records, agent records, boot id,
and scope invocations, and emits a report before it changes anything. Absence
of a pane is not proof a grant is free, because failed launches retain records
(`rs/agentctl/src/subagents.rs:12508`). It never reaps a held, live-owner, or
unverifiable lane. Its automatic actions are exactly the proven ones: drive
committing requests forward, expire unclaimed grants, unclaimed runtime, and
queue leases, adopt or disprove launching intents through the fence protocol
above, complete releases that hold a `release-proof`, compact old archive, and
orphan what it cannot verify.

## Disk: the hard-cap reality

No current mechanism is a deterministic disk reservation, and this design does
not pretend the ledger changes that. A ledger sum is sound only when it is at
most physically allocated bytes minus a filesystem reserve, every writer is
inside a cap, and sharing escapes are closed.

- **Sparse is not reserved.** Per-slot ext4 images and the btrfs worktrees
  image are sparse files created by `truncate`; the guest hard-stops at its
  ceiling, but ceilings sum past the host, so host exhaustion can arrive
  first, possibly as I/O errors across an image rather than a clean refusal.
  Chunked `fallocate` under a sparse device does not fix it: a byte count is
  not a position, and guest discard punches holes below any admitted sum. The
  reservation primitive is full allocation of `[0, N)` before formatting,
  `nodiscard`, loop-queue discard off, trim refused except in a shrink. That
  is precisely the #2814 wrkslots-image-reservations design, consumed here
  through the token interface rather than restated: a disk pool is
  enforcement-eligible only when its substrate has passed that issue's proofs
  and implements the six token operations.
- **Simple quotas bound new allocation, not logical footprint.** Extents are
  charged to the first allocator; a reflinked or snapshotted neighbour file
  costs the recipient about nothing until copy-on-write, and the original
  keeps the charge after deleting its copy. A nested subvolume gets its own
  unlimited qgroup — which is also why an uncapped unnamed qgroup pauses a
  pool above. For host protection this is acceptable if unexpected subvolumes
  are refused or a level-1 qgroup verifiably auto-inherits, and if fairness
  claims exclude shared bytes. The design makes no per-lane logical-footprint
  claim, enables quotas only on fresh images, and treats the bound as unproven
  until the gated root proof passes; the measured enforcement in tree today is
  full qgroups on a small test image, and the real-loop test never writes past
  quota (`py/wrkslots/tests/test_worktrees_image.py:3377`).
- **Ext4 is the simple true ceiling** — guest size includes metadata, no
  compression, reflink, or snapshots, separate inode exhaustion — at full
  physical cost, a mount per lane, and offline shrink. Fully allocated plus
  `nodiscard`, it stays the fallback if quota probes fail, behind the same
  token interface. XFS project quotas avoid the nested escape but have zero
  implementation here and unverified reflink charging; a related-work line,
  not a candidate for version one.
- **Writers outside caps are enumerated, not assumed away.** Caches, shared
  object stores, temp space on the same device, unboxed service state, and
  the unlaned reserve each appear in status with bytes, as bounded, measured,
  or floor-carried. Floor protection retires only when that table empties, per
  #2814 wrkslots-image-reservations.

Probes still needed, all on disposable images and most needing root: simple
quota over-quota error shape, nested subvolume and level-1 inheritance,
snapshot, reflink, and copy-on-write charging, inline data and many-small-files
metadata, delete-return lag, limit persistence across remount and boot; full
`fallocate` through format, mount, trim attempt, and grow, with copy-on-write
and reflinked backing files as negative controls; host-full behaviour on
disk-backed guests and metadata reserve sizing. These are the #2814
wrkslots-image-reservations M0 proofs; this design adds no second set, and
because eligibility is opaque they block enforcement of a pool, not the
scheduler that would grant against it.

**What shadow can claim before the probes:** that the arithmetic, queueing,
fairness, and latency are right, that profile sizes fit observed usage within
the sampler's stated limits, and that the inventory of lanes is complete. It
cannot claim any lane was or would have been physically bounded, and shadow
reports label disk pools shadow-only so a green week is never read as a
substrate proof.

## Memory, CPU, and evidence

`MemoryMax` is a ceiling, not a reservation: it counts anonymous memory, page
cache, and tmpfs, and exceeding it invokes the OOM killer inside the unit.
Deterministic availability comes from the sum, so version one makes the
granted bytes and the maximum the same number, and admission keeps
`sum(admitted MemoryMax) + unlaned reserve <= memory budget`, with `floor_bytes`
held separately as physical headroom rather than double-counted in either.
There is no burst limit above the grant. That costs utilization — idle granted
memory is not re-sold, and a lane cannot borrow a neighbour's headroom for page
cache — and the cost is accepted openly, because a burst limit is exactly where
"guaranteed" quietly becomes "usually". If shadow data shows the cost is large,
a later design can split request from limit with the numbers in hand; it may
not do so by drift.

The guarantee has a stated edge while legacy lanes drain. A capped component
and the unlaned slice are bounded by their `MemoryMax`; an uncapped legacy
runtime has none, so it is excluded from the deterministic ceiling guarantee
until its next restart takes real caps or it drains, however faithfully its
face value is counted in the budget sum and however carefully the clamped
headroom arithmetic keeps its excess from being re-sold. It can still grow
into physical memory a capped neighbour was promised, which is why status
names such components and no availability claim for the pool is made while
any remain — the arithmetic is enforced, the ceiling is not yet.

**The OOM victim is decided by hierarchy, not hope.** `memory.oom.group=1` on a
run scope proves nothing about a lane-slice OOM, where badness can pick the
harness. So the grant is split before anything runs: the lane slice carries the
granted `MemoryMax`; inside it a harness scope capped at `harness_memory_bytes`
and a work slice capped at the remainder minus a configured cgroup-overhead
margin, child caps summing to the grant minus that margin, so the lane ceiling
is unreachable by construction and every OOM happens at a child whose owner is
known. Run and gate scopes live in the work slice with `memory.oom.group=1`,
swap zero, and lane-local sub-allocations recorded in the grant's runtime
sub-record: a sole work scope takes the work cap minus a work-slice overhead
margin, concurrent work scopes split that reduced sum by recorded
sub-allocation or the later one refuses by name, and sub-allocations never sum
past it. The second margin is measured, not decorative: slice 0 found
slice-level kernel charge outside the children, so a run cap equal to the work
cap OOMs at the work slice, attribution included, and concurrent
sub-allocations summing to the full work cap could do the same before either
child cap (the slice 0 probe report; the observed overhead proves non-zero
and does not size either margin). An offender therefore dies whole, inside
its own
sub-allocation, while the harness that must report the death still has its
bytes. No `MemoryHigh` (reclaim throttling creates spurious pressure), no
`MemoryMin` or `MemoryLow` (they protect from reclaim, they do not preallocate,
and their behaviour under this delegation is unverified), and live readback of
every property after applying it: slice limits today are runtime-applied with
exit-code checking only, omitted keys are not cleared, and removing a limit can
leave the runtime value in place (`py/wrkslots/sandbox.py:745`). An aggregate
slice cap over lanes is a backstop only, never the mechanism, because an
aggregate OOM can kill an innocent lane. A disposable-lane probe has shown
the run scope, not the harness, dying, with the lane ceiling untouched; the
margin sizes at real process counts, concurrent scopes, and manager restart
remain probe items, not assumptions.

**Unlaned work gets a slice, not a name.** One canonical unlaned slice carries
`MemoryMax` equal to the reserve and swap zero. Every sanctioned launcher
places grantless work in a scope under it: the gate when no grant names it,
agentctl for unslotted and headless launches — a hook and a cap, added in
agentctl itself, without which the memory pool may not leave shadow — and
wrkslots for anything it runs grantless. Per-scope caps come from the
launcher's declared need where it has one; within the reserve there is
deliberately no per-job sum, so the unlaned guarantee is exactly a partition
ceiling: unlaned work cannot exceed the reserve or touch a lane's bytes, and
unlaned jobs can still OOM each other, which status reports as the price of
staying unlaned. Arbitrary same-uid shells and deliberately old binaries are
outside writers, guarded by the floor and named by inventory; the ledger is
cooperative infrastructure for one user's lanes, not a security boundary
(`py/wrkslots/sandbox.py:218`), and it claims no guarantee against them.

Two slice defects are prerequisites, not polish. Slices must root at one
canonical user slice instead of nesting under the caller's enclosing slice, or
different launch contexts create different aggregates and CPU weights stop
being comparable (`py/wrkslots/sandbox.py:633`). Slice names must carry the
project identity, or identical slot names across projects share limits
last-writer-wins (`py/wrkslots/sandbox.py:676`).

**CPU shares fairly and is not admitted.** Each profile carries a `CPUWeight`;
lanes under the canonical slice share contended CPU in proportion, and an idle
lane's share is used by others, which is the point. A profile may also carry a
`CPUQuota` ceiling, but quotas are caps, not guarantees, and no CPU sum is
checked at admission. Lane count is bounded indirectly by disk and memory, gate
count and exclusivity still bound heavy concurrency, and exact-core reservation
stays a dagrun timing tool inside an exclusive gate. If CPU ever needs to be
scarce, it becomes a pool like the others; nothing in the record shape prevents
it.

**Evidence is excluded from the lane and bounded anyway.** Registry, journals,
ledger, logs, and run evidence live outside lane quotas, as the evidence
component and the pool's unsold reserve. Exclusion without a quota would make
evidence the leak; a quota without a reserved minimum would let a lane at its
disk limit fail to record its own failure. Logs rotate within the allowance,
artifact copies past it are a `disk-delta` or a refusal by name, and the unsold
reserve is never granted to anyone.

## Failure policy and last-resort reclaim

What happens on failure is configuration with safe defaults, chosen per pool in
the host file, never an agent's judgement at 3 a.m.:

- `on_orphan = "leave"` (default) or `"reclaim-if-custody-proven"`: an orphaned
  disk grant is reported and held, or reclaimed only when custody proof below
  passes in full. Unverifiable is always leave.
- `on_provisioning_failure = "leave"` (default) or `"rollback"`: keep the
  half-provisioned state for recovery, or roll back through the journal.
  Rollback never deletes storage the journal does not name, and completes only
  on the same `release-proof` as any release.
- `on_memory_oom = "leave"` (default) or `"stop-lane"`: the scope's OOM is
  recorded against the grant either way, so profile sizing sees it.
- Caches and scratch default the other way, reclaim first: they are
  reproducible, and #2940 scratch-ttl-reservations entries carry their own TTL
  and purpose.

Reclaim is an explicit command with a dry-run plan, a named target in bytes,
and a fixed order. It stops as soon as the target is met, every deletion it
performs is a claimed intent like any other side effect, and it refuses to
improvise past the last rung:

1. Expired scratch reservations, oldest expiry first.
2. Build caches of stopped lanes and completed runs, largest first.
3. Completed run grants whose evidence copy is recorded.
4. Lanes past the teardown rung of the heartbeat ladder, rescue first, through
   the existing teardown path (#1293 wrkslots-ttl-escalation-teardown), never
   around it.
5. Stop. Report the shortfall and the grants that hold the bytes.

Within a rung the order is total (expiry or size, then grant id), so two runs on
the same state plan identically. Custody-safe means, for anything that ever
held work: owner released or proven dead, no hold, generation match, dirty and
unpushed state rescued and read back, scope proven absent or empty. A live,
held, dirty-unrescued, or unverifiable lane is never a reclaim candidate at any
rung, and admission never triggers reclaim synchronously; a queued request may
report reclaimable bytes by rung, beside its never-reclaimable line, so a person
or a timer can decide to run it. That separation keeps deletion off the
provisioning critical path and out of the ledger lock.

## Shadow mode

Version zero changes nothing, and it tracks reality, not an alternate history.
The two models are kept apart on purpose. For each real create, start, revive,
run, or gate decision the hook first records the **counterfactual**, defined
below: grant, queue, refuse, or unverifiable, with numbers, given the actual
occupancy at that moment. Then, if the work actually starts, its
components are **force-recorded as actual shadow occupancy even when the
counterfactual queued or refused it and even when the sum goes over budget**;
if the work never starts, nothing is occupied. A shadow component therefore
never sits in a queue refusing work that is in fact running, later
counterfactuals are judged against what really ran, and over-budget shadow
sums are the finding, labelled as such, not an invariant violation. Occupancy
ends when the real lane or run ends, by the same hooks, or when independent
inventory proves it gone. In a mixed stage the same rule applies per component:
enforced memory is really granted or queued, shadow disk is counterfactual plus
forced occupancy, and a shadow component never delays an enforced grant. Queue
behaviour itself — protection, backfill, leases — is exercised by the model,
the unit tests, and controlled drills on disposable enforced pools, because a
shadow that cannot delay anything cannot observe a queue forming, and the
report must not claim it did.

**The counterfactual is a defined hypothetical, not the pass run on records
the pass excludes.** Shadow components have no queue state and are excluded
from every enforced sum, and admissibility above is defined only over
enforced pools, so the shadow sum needs its own definition. For one shadow
pool, at the moment the hook calls, in the ledger lock and before any
enforced component of the same request is decided:

- **Hypothetical occupancy** is the live forced shadow components on that
  pool at face value — expanded profile bytes for work a hook saw start, the
  actual new ceiling where a hook saw a grow, imported face value for what
  predates the hooks — with no committing or queued term, because shadow has
  neither.
- **Hypothetical sellable** for memory is `budget - unlaned reserve`. For
  disk it comes from the latest installed pool snapshot, whose age and source
  the answer names; a bounded hook never refreshes one, the timer and
  reconciler do, outside the lock. A substrate snapshot gives the enforced
  formula unchanged, `min(cap, N) - metadata reserve - encumbrances - unsold
  reserve`. Before a substrate exists an inventory snapshot — qgroups,
  sidecars, and caches by item identity, from the independent inventory —
  gives only a cap-only upper bound, `cap - encumbrances - unsold reserve`
  with metadata unknown, labelled as such; cap-only decisions count toward
  coverage and latency and toward none of a disk pool's exit counts below.
  The two sources are separate snapshot records, never overwriting each
  other, and a substrate snapshot is used whenever one is fresh.
- **Encumbrances are the unattributed remainder.** A shadow lane's real
  qgroup or sidecar is in the snapshot and its component is in the occupancy,
  so snapshot items attributed by identity to a live shadow component are
  excluded from encumbrances at install time, exactly as ledger tokens are
  on an enforced pool. A snapshot whose items cannot be attributed, a stale
  snapshot past the same 15 minutes, none at all, or an unreadable pool makes
  the counterfactual `unverifiable` by name — a fourth answer shadow needs
  and enforcement does not, never silently a grant or a queue.
- **The answers.** Refuse when the request exceeds the pool ceiling before
  encumbrances and occupancy, or its owner's whole quota, or cannot be
  understood, as enforced. Otherwise grant when its bytes fit hypothetical
  free bytes and its owner's hypothetical quota — live shadow occupancy on
  that pool, plus lane count over live lane grants — and, for memory, the
  same clamped headroom condition computed over shadow runtime. Otherwise
  queue, which here means precisely *would queue now*: it could fit a drained
  pool and quota but not the current free bytes, headroom, or over-budget
  sum. There is no position, no protected surplus subtracted, no backfill
  order, no lease, and tier is recorded but unused, because no queue exists
  to hold any of them; a report that read a shadow queue as evidence about
  starvation would be inventing the mechanism under test.

A request is judged per shadow pool, and the combined shadow answer is
refuse if any pool refuses, else unverifiable if any is, else queue if any
queues, else grant. In a mixed stage that answer sits beside the real
enforced one and influences nothing: work the enforced pools queue does not
start and occupies no shadow bytes, whatever its shadow counterfactual said.

Hooks are bounded and fail open, in shadow only. A hook calls the ledger with a
250 ms trylock and a 2 second total timeout; on timeout, lock contention, or
any ledger error it drops one small atomic file in `spool/` and returns success,
and the report counts spooled and lost observations by name. Real work is never
failed or measurably delayed by shadow, where measurable is defined before the
week starts: hook wall time is timed monotonically around the call, and the bar
is p99 under one second and no call over the 2 second bound, reported with the
sample count. Enforcement hooks fail closed instead, which is part of what the
stage change means.

`spool/` is the one client-writable directory, and every shadow event,
delivered directly or spooled, goes through one idempotent lifecycle.
Each observation carries an observation id derived from the client's
operation id and the event (counterfactual, started, ended), that
operation id, the work identity and the components the operation
started, the event time, and a hash of its payload. A hook publishes a
spool file as `<observation-id>.<payload-hash>.<random-nonce>` by a
no-replace atomic rename, retrying under a fresh nonce on a collision,
and touches nothing else: naming the file for the observation alone
would let a second, differing payload replace an uningested first one
before either could be quarantined, where unique names let both survive
to be judged. Ingestion proper is bounded local work and nothing else.
At the start of every invocation the ledger takes a bounded batch in its
lock — its own `spool/`, `observations/`, `idempotency/`, and grants,
no inventory, no subprocess, no foreign walk: an id already tombstoned
with the same hash is a duplicate and changes nothing, the same id with
a different hash is quarantined and reported, a malformed file is
quarantined by name and blocks no enforced decision, and a spool file is
removed only after the observation or quarantine record and its
tombstone are fsynced, so a crash mid-ingestion replays rather than
loses or double-counts. An observation older than the tombstone horizon
is quarantined as expired rather than judged against tombstones already
compacted away.

Arrival order decides nothing; the operation's state machine does, by
causal rank rather than event time, which no clock here is trusted to
order. Occupancy is keyed by operation as well as work, and `ended` is
terminal for exactly that operation: it is tombstoned even where no
`started` was ever seen, removes only the occupancy that operation's
`started` created — never a newer operation's on the same lane — and
resolves a pending `started` to history. A `started` that arrives after
it, in the same batch, a later batch, or directly, is recorded as
history and never creates live occupancy, so no replay or reordering
resurrects work that ended. "No `ended` stands" cannot be read off the
tombstones alone, though: an invocation's general batch is bounded, so an
earlier spooled `ended` may sit uningested beyond it while the tombstones
say nothing. **Before any `started` applies, direct or pending, its own
operation is drained first.** In the ledger lock, at application time, the
ledger ingests spool files naming any of that operation's observation ids,
up to a second bound of the batch's size — in-lock spool work stays bounded,
at twice the batch at most — under the duplicate, quarantine, and fsync
rules above. If any such file remains after that bound, application is
deferred entire, never made on the partial scan; the files already ingested
stay ingested, so a later cycle makes progress rather than meeting the same
backlog forever. Only a completed targeted ingestion lets the `ended`
tombstone be rechecked and believed. A direct `started`, the caller
reporting an actual start, then applies at once where no `ended` stands, is
history where the targeted ingestion found one, and where that ingestion
could not complete is recorded pending in `observations/` exactly as a
spooled one is, with no occupancy — the hook still returns success, shadow
failing open, and the observation is deferred, not lost and not believed.
A spooled copy of that same `started` found by the targeted ingestion is
the same observation, not a second one: the direct report applies or
defers it on the terms above, where a differing payload quarantines as
above and applies nothing.
A spooled `counterfactual` cannot reconstruct its moment — the occupancy
and snapshot it should have been judged against are gone — so it is recorded
`unverifiable-spooled`, counts toward coverage and toward no exit count.
A spooled or deferred `started` is likewise not applied on its own say-so:
the reconciler or timer confirms it **outside the lock**, against live state
and the independent inventory, that work being exactly the foreign walk the
lock forbids. It then retakes the lock briefly and runs the same targeted
ingestion and `ended` recheck there, at application time rather than
confirmation time — still pending for a later confirmation cycle, on no
stale confirmation, where the targeted files exceed the bound: still live
and not ended, the occupancy applies with its event time; ran but no longer
live, history only; a complete inventory finding neither, unconfirmed and
reported, no occupancy; inventory unavailable or incomplete, still
pending. No
enforced decision ever waits for that confirmation. A spool backlog past
one batch makes new shadow counterfactuals unverifiable, and a pending
`started` does the same for the pools it names, since the occupancy they
would sum is known to be incomplete.

Peaks are sampled, and the sampler's limits are part of the record. Qgroup
referenced is a current counter with no peak, so a user timer samples qgroups
and cgroup `memory.peak` every 60 seconds by default; a sampled disk maximum is
a lower bound that misses peaks shorter than the cadence, and profiles are sized
from it plus a stated margin and every observed quota refusal, never from the
sample alone. Cgroup peaks are read at scope stop, before teardown removes the
scope, with the timer as backup; a scope that disappears unsampled records a
missing peak by name, never a zero.

Recorded per decision, with denominators: request kind, profile, owner, tier;
counterfactual and numbers; actual outcome and forced occupancy; hook wall time
and lock hold time; pool free and granted before and after; contended or not;
and, at release, observed usage within the sampler's limits beside the profile.
Recorded per day: coverage from an **independent inventory** — wrkslots registry
and journals, sidecars and sysfs qgroups, systemd scopes, gate runs, agent
records — compared against what hooks saw, so coverage is not the hooks grading
themselves; unclassified or unknown-bytes records; host exhaustion and OOM
events and whether the counterfactual had queued or refused the work involved;
writers-outside bytes by row.

A week is a minimum, not a deadline. Enforcement for a pool requires all of:

- At least seven consecutive days, at least 100 decisions touching that pool
  including every request kind it serves, and at least 500 hook calls host-wide
  before any p99 is quoted; below 500 the report gives p95 and maximum and the
  shadow extends. Low volume extends the shadow, it does not lower the bar.
- Contention actually observed: at least 20 contended decisions (a shortfall, a
  counterfactual queue or refusal, or an over-budget forced sum) and at least 5
  counterfactual queues, natural or from labelled controlled drills on
  disposable pools. An uncontended week proves the arithmetic of plenty and
  exits nothing.
- Lifecycle actually exercised: at least one lane restart or revive and one
  reconciler cycle over real records, and either a reboot observed or an
  explicit owner waiver naming the simulated boot-id test that stands in for it.
- Independent inventory coverage complete: every lane and run that existed was
  seen by a hook or named as a bypass with an owner. Zero unclassified records,
  zero lost observations unexplained.
- Every disagreement between counterfactual and actual outcome categorized:
  profile too small, pool too small, legacy bypass, outside writer, or ledger
  bug. Zero unexplained, zero ledger bugs open.
- No shadow-caused failure, and hook delay inside the defined bar above, with
  denominators.
- Profile sizes re-derived from observed usage, sampler limits and margin
  stated, and the changes written into the host file with the shadow report
  cited.
- For memory, the unlaned slice and every sanctioned launcher's hook in place;
  for disk pools, the #2814 wrkslots-image-reservations substrate proofs passed
  for that substrate. A green shadow week never substitutes for either.

## Invariants worth model checking

The scheduler and state machine are small enough to model, and the properties
below are stated to be checkable, in TLA+ or an equivalent, against interleaved
submit, renew, commit, refuse and requeue, claim, release, expire,
config-change, crash, and reboot actions, concurrent passes included — a
caller may pause between any two of its steps, including just short of a
`reserve`, `raise`, or `close-commit`, a journal write, or a subvolume or
scope creation, a retry or the reconciler may drive the same committing
request meanwhile, and spool observations may arrive in any order, in
backlogs past the general and targeted bounds, beside direct reports —
with the #2814 wrkslots-image-reservations token sum as a second actor that
can refuse, drift its encumbrances, shrink N, be unavailable, fail to prove
a close, compact superseded operation tombstones, and return deleting bytes
late, and its per-token commit-fence registers and every side-effect owner's
fence registers as state of their own. Crashes are modelled as losing any
suffix of un-fsynced writes; the design fsyncs before answering, so an answered
grant is never in that suffix. Shadow occupancy is outside every enforced
sum below by construction; its lifecycle is property 9's alone.

Safety:

1. No new enforced grant or delta makes a pool's committing-plus-granted sum
   exceed sellable at its commit; for memory that sum plus the unlaned reserve
   is at most the budget, headroom subtracts every committing request's
   memory in full and granted unallocated clamped per component, so no
   two concurrent passes grant against one `MemAvailable`, and the
   ceiling half of the property ranges over capped
   components and the unlaned slice only, an uncapped legacy runtime being
   counted at face value and guaranteed nothing until restart or drain. For
   disk, at the instant of each authoritative `reserve` or `raise`, the token
   sum at its new sizes plus current encumbrances, current metadata reserve,
   **and the unsold reserve** is at most `min(cap, current N)` under the
   ceiling the intent carried — encumbrance drift since selection can refuse
   a commit, never enlarge one. A sum already over
   sellable — legacy import, shrunk budget or cap, encumbrance growth — is an
   over-budget state that grants no positive component until it drains, not a
   state the model assumes away or a grant anyone revokes.
2. A component's bytes change only by an applied delta request; no transition
   resizes a grant silently, and config edits affect only future grants and
   the queued-request sweep.
3. At most one non-terminal grant exists per identity, at most one pending
   delta per (grant, role), at most one token per component for the
   component's whole life, across requeues as across deltas — each commit
   attempt presents operation ids and a commit generation of its own against
   that token, later attempts and later requests at strictly higher
   generations, an attempt advances only on a proven refusal and an
   exact-generation close of every intent token, replaying an operation
   never applies it twice, and however many drivers an attempt has and
   however long one paused, no `reserve` or `raise` takes effect below its
   token's highest generation, at or below its closed-through generation,
   or for a retired token, and no stale `close-commit` cancels or resizes a
   later attempt's sidecar — the register answers after the tombstone is
   compacted and where the token was never presented, and every ledger
   commit transition compare-and-swaps on (attempt, generation, phase) —
   at most one runtime component per grant is
   reserved, launching, or attached, and at most one live claim per
   component, at the current fencing generation. No side effect, durable
   local record included, is performed under a generation below its
   component's fence register, and no absence proof is followed by the
   journal or creation it disproved, however long the stale caller paused.
4. A disk component reaches released or cancelled by exactly one of: an
   unprovisioned token cancel on proof no storage was created; a journal
   rollback ending in `release-proof`; a custody record plus `release-proof`
   for anything that held work; or a reproducible-goods rung (expired scratch,
   stopped cache) plus `release-proof`. Expiry, orphaning, reboot, queue
   leases, and reconciliation alone never release provisioned disk.
5. Runtime launching or attached implies a fsynced intent naming its unit and
   incarnation, written before the scope could exist; runtime returns to none
   only on proof of absence or emptiness, adoption failure with that proof, or
   a boot change. Attached implies the current boot, and the first iteration
   of every pass voids every other-boot runtime component before any sum is
   computed or replacement admitted, with no reconciler run in between.
6. A refused or malformed request changes no grant; a corrupt live record
   blocks new grants and changes nothing else; a paused pool blocks only
   requests that touch it.
7. No request other than a protected request P grants inside P's reserved
   budget surplus, headroom surplus, or owner quota, whatever its tier, age, or
   sort; the protected set is pairwise pool-disjoint; and a quota-blocked or
   paused-pool, over-budget-pool, or `blocked-by-permanent` request is never protected.
8. Every answered GRANT is durable before the answer, tokens included: after
   any crash the grant exists with the answered bytes, or a committing request
   with its full intent list does and no answer was given.
9. Terminal records leave the live scan in their terminal transition, and no
   archived record, corrupt or not, can block a pass. Shadow and `spool/`
   change no enforced answer and hold the ledger lock for no foreign work:
   ingesting an observation twice is ingesting it once, no spool file
   replaces another, no `started` — direct or pending — applies before its
   operation's targeted spool ingestion completes, an over-bound targeted
   backlog deferring it with no occupancy, so an `ended` operation's
   `started` never recreates live occupancy in any arrival order, an
   uningested `ended` beyond the general batch included, and no `ended`
   removes a newer operation's, and a malformed, pending, or backlogged
   spool makes shadow
   counterfactuals unverifiable, never enforced decisions wrong.

Liveness, under the temporal assumptions named in "Fairness" — never a bare
"eventually" an earlier pass could have satisfied, and never over every
queued request: passes kept running; for a request claimed to grant, its
lease kept renewed, from some point continuous eligibility with every
older overlapping request granted, gone, or thereafter ineligible, then
after protection sellable persistently covering need plus
never-reclaimable, enough holders releasing or reaching a reclaim rung
and staying released, and the joint pass, budget, headroom, and
authoritative-substrate condition recurring; the reconciler running
periodically; and arrivals finite in any bounded interval. Property 11
needs assumptions of its own, stated with it:

10. A queued request nobody renews eventually expires, where it has not
    first granted, been cancelled, or been refused by the
    config-generation sweep naming the changed key. A renewed request
    meeting the assumptions above eventually grants — in particular a
    protected request grants once enough holders release and headroom
    clears, whatever arrives later. Nothing more is claimed: a renewed
    request that stays quota-blocked, on a paused or over-budget pool,
    `blocked-by-permanent`, or without the joint condition may queue
    indefinitely, naming its blocker in every answer, and granting,
    refusing, or expiring it anyway would be the defect, not the property.
11. Provided each touched substrate is eventually available and its
    `reserve`, `raise`, `close-commit`, `cancel-unprovisioned`, and
    `release-proof` operations
    eventually succeed or refuse with proof, and systemd and every
    side-effect owner's state are eventually readable: every committing
    request eventually applies or returns to queued at its next attempt,
    every unclaimed grant and unclaimed runtime eventually
    releases, and every launching intent is eventually adopted or disproven.
    Without those assumptions there is no unconditional completion to claim,
    by design — an unproven commit or launching intent keeps counting and
    keeps being reported, for as long as the proof is unavailable, because
    re-selling its bytes is the one outcome safety forbids. Every orphan is
    eventually reported under the reconciler assumption alone.

Properties 1, 7, 8, and 10 are the ones prose most often gets wrong — two sums,
a tier credit against protection, a crash inside commit, and headroom against
eventual service — and they should be modelled first, with the pass algorithm
transcribed rather than paraphrased.

## Migration and the version fence

Every slot runs its own checkout's gate, and old clients ignore the ledger root
and new fields exactly as they ignore priority today (`scripts/gate.py:332`).
Determinism therefore needs old clients to fail closed on something they
already parse strictly, per surface, or the fence is a hope. Pool-by-pool
enforcement and old-client fences are different axes, and conflating them was
the binary key's defect: the **stage** is encoded in the key's value and read
by new clients, pool by pool, while an old client sees only an unknown key and
refuses the whole surface. First enforcement on a surface is therefore the one
step that ends old clients there; later pools change only what new clients do.
There is no stage in which an old gate keeps running unenforced beside enforced
memory, and a design that needs that stage has chosen the old gate over the
guarantee.

Stages are monotonic in version one: absent (shadow), `memory`, then disk
**pool by pool**, and the fence value says which pools, because a bare
`memory+disk` checked against the lane pool alone leaves a dedicated
evidence, cache, or scratch pool in no stage at all. A project's value is
`memory`, or `memory+disk[<pool>,...]` naming, sorted, exactly the enforced
disk pools mapped to that project in any role. Roles on one image are one
pool and change together; a dedicated evidence or cache image is its own
pool, may enforce before or after the lane pool, and until it does its
components are shadow beside enforced lane tokens, which the mixed-stage
rules already cover. The single source of truth is each pool's
`enforcement` in the host config; a new client asks the ledger to validate the
fence value it read against the pools as a set equality — `memory` exactly
when the memory pool is enforced and this project's disk pools are all
shadow, the bracketed list exactly the enforced ones, no pool enforced whose
writing surface is unfenced (below) — and a mismatch refuses by name rather
than letting two files disagree quietly. Disk enforcement before memory is
not a stage: the list only ever grows under `memory`, and rollback unwinds it
in reverse.

- **Gate:** `resource_ledger = "memory"` as a top-level key in the blackout
  config file, and it stays `"memory"`: disk enforcement is per project and the
  gate makes no disk decision, so a host-wide disk stage would be a lie in
  either direction. Current gate code refuses every start when
  that file holds anything but blackout tables (`scripts/gate.py:1021`), and it
  loads the file before honouring the blackout override or the nested-parent
  check (`scripts/gate.py:4459`), so neither is a bypass. Its error names
  neither the key nor a remedy — only that only blackout tables are allowed
  (slice 0 probe, current and two old readers) — so operator guidance must
  come from the procedure, not that message; and a gate from before the
  blackout feature cannot see the fence at all, so a stage change inventories
  checkout ages or excludes such gates explicitly. New gate code reads
  the fence from the default path always, whatever `--blackout-config` or
  `$GATE_BLACKOUT_CONFIG` says about windows. The slots file is not a fence:
  unknown keys there only cap at one (`scripts/gate.py:736`). The admission hold
  is not a fence either: it is checked only before preflight, and its release
  command would remove the fence as a side effect. It is, however, the drain
  tool below.
- **Wrkslots:** a non-ignorable project config key carrying the same stage
  string, the mechanism #2814 wrkslots-image-reservations already designs for
  its reservation image, deployed build-before-key, per project — so one
  project's pool list can grow while another stays at `memory`, which the
  host-wide gate key cannot express and does not need to, the gate having no
  disk decision of its own. Old editions must refuse naming the key, whatever
  its value; slice 0 showed current and old readers in both editions doing
  so at the shared loader, mutating subcommands still unexercised, and
  listing the key in `ignorable_keys` turning refusal into a warning in
  both editions — so the fence writer asserts it is not listed there.
  `memory` is set on every
  project the host serves, since the memory pool is host-wide and an unfenced
  project would mint grantless lanes; only the pool list is per project, and
  a pool joins it together with that image's #2814
  wrkslots-image-reservations reservation-image key, never one without the
  other.
- **Scratch and any standalone cache service:** their own surfaces, not
  passengers on the wrkslots key. A dedicated scratch pool enforces only
  behind a non-ignorable key in the #2940 scratch-ttl-reservations tool's own
  config, with the same old-reader experiment; until that experiment passes
  the pool stays shadow however ready its substrate is, and the ledger
  refuses a host config that enforces it. A cache written only through
  wrkslots rides the project fence; one with its own writer needs its own.
- **Agentctl:** no config fence of its own is claimed. Memory enforcement
  requires the host-installed agentctl that preflights slotted launches and
  places unslotted and headless ones under the unlaned slice; slotted starts
  are additionally refused at the wrkslots choke point whoever asked. A
  deliberately run old binary is an outside writer, named by inventory, not a
  fenced surface.

What each stage permits, exactly:

| Work | Absent (shadow) | `memory` | `memory+disk[pools]` (per project) |
|---|---|---|---|
| Old gate or old wrkslots, fresh start | today's behaviour | refuses (wrkslots names the key; the gate error does not) | refuses |
| New client, new lane | shadow hooks, today's caps | memory granted or queued, caps on; disk shadow | tokens for listed pools committed before grant, unlisted pools shadow |
| New client, restart or run | shadow hooks | runtime granted or queued | as `memory`, plus run tokens for listed pools |
| Scratch or standalone cache | today | today, pool shadow | only behind its own surface fence, above |
| Grantless sanctioned work | today | unlaned slice only | unlaned slice only |

And the cases a fence is usually hand-waved past:

- **Running** work is never killed or resized by setting a fence; it finishes,
  counted as legacy or forced occupancy until it does.
- **Queued, deferred, and invisible** gate processes loaded their config
  before the key existed. The invisible ones are the trap in the obvious
  drain: the gate loads the blackout file, fence included, *before* it waits
  on the admission hold (`scripts/gate.py:4459`, `scripts/gate.py:4476`), and
  a hold-waiter sits in neither `queue/` nor `deferred/` — so holding, waiting
  for those directories to empty, writing the key, and releasing the hold
  waves through exactly the old processes that arrived during the drain,
  fence unread. Any procedure that enumerates only ticket files is wrong;
  the one below enumerates processes.
- **Rerun and nested** gates are fresh processes that load the blackout file
  first, so an old checkout refuses both; a new rerun or nested phase runs
  inside its parent grant and buys no host bytes, and a nested claim with no
  parent run record is a fresh start, as today.
- **Environment overrides:** `$GATE_BLACKOUT_CONFIG` or `--blackout-config`
  pointed elsewhere still bypasses an old gate's fence, `HOME` pointed at an
  empty directory bypasses blackout, defer, and floor at once (every gate
  default is under `~/`), and `$GATE_ADMISSION_DIR`
  moves gate tickets without touching the ledger root. New code reads the fence
  from the default path under the real home regardless; the old-client override
  is a deliberate
  same-uid act, bounded by the lane or unlaned slice it runs in, detected by
  inventory as a scope the ledger does not own, and excluded from the guarantee
  by name.

**Every stage change is one quiesced operator procedure**, because legacy
import, a pool's enforcement, and a fence write are three files and the gaps
between them are where an uncounted lane is born. Its scope is the host for
`memory`, and one project plus the pool's writing surface for a disk pool.
A wrkslots disk pool's old fresh starts already refuse on the memory key,
but a scratch or standalone-cache surface meets its first fence here, and
no scope may assume the other case. The fence therefore goes in **before**
the decisive scan and import, not after them: quiesce binds only new
clients and the gate hold only the gate, so an old wrkslots or scratch
client starting after a process scan, creating during the import, and
exiting before a final scan would be invisible to every scan and missing
from the import — the one interleaving a scan-then-fence order cannot see.
In order:

1. **Quiesce.** The ledger records a migration quiesce for the scope, which
   new clients check before any create, run, launch, or scratch write and
   refuse by name; timers and sanctioned launchers for the scope are
   stopped. For `memory`, and any pool gate-started runs draw on, set the
   gate admission hold with an end well past the procedure and check it at
   every step. Neither is claimed to bind an old client outside the gate.
2. **Write every fence in the scope.** For `memory`, the gate key and every
   project's wrkslots key; for a disk pool, the project's updated pool
   list with the image's reservation key, or the scratch or cache
   surface's own key — all of them, fsynced, before anything is scanned
   decisively. An old fresh start on a written surface now loads its key
   and refuses before it can wait on anything; whatever started before its
   key, or between two keys, is exactly what the scan and import below
   exist to catch. Until step 5 the fence and the pool's enforcement
   deliberately disagree: new clients are quiesced and refuse either way,
   the set equality is not yet validated, and an abort restores the fence
   before the quiesce is released, so nobody is released into the
   mismatch. The hold stands through this step, because pre-fence
   hold-waiters loaded their config before any key existed; a hold found
   expired before those waiters are dealt with is re-set and the scan
   restarted, the fence already stopping fresh old gate starts and any
   waiter it loosed being there to classify.
3. **Drain files, then processes, decisively.** `queue/` and `deferred/`
   empty by finishing or owner cancellation — the hold stops new starts,
   not tickets already past it — while admitted running work finishes
   untouched. Then inventory same-uid processes by (pid, starttime) and
   entry point: gate, wrkslots, agentctl, the scratch tool, a standalone
   cache service. Each in-scope process is classified admitted and
   running, in-flight (a create, run, or launch that started before its
   fence, waited out, never killed mid-provisioning), or pre-admission,
   hold-waiters included (terminated by the operator, or left to its own
   wait timeout — it cannot simply be waited out while the hold stands,
   and terminating it ends a waiter, not work). Admitted and running is a
   narrow class: work that can start nothing in scope except a fresh
   subprocess, which the fence or the quiesce refuses. A resident old
   client that could issue a further in-scope write from config loaded
   before the fence is in-flight however idle it looks, and is stopped by
   the operator or the procedure waits. An unclassifiable in-scope process
   aborts the procedure. Repeat the scan until only admitted and running
   processes remain. A deliberately disguised binary is the outside
   writer already excluded by name; this scan is for sanctioned paths,
   and says so.
4. **Import under quiesce and fence.** Only now, when no sanctioned client
   in scope can start and everything that started before its fence has
   finished or is running admitted, import or refresh that pool's legacy
   grants and reconcile its snapshot. A lane or scratch entry created in
   any earlier gap is in this inventory whether or not its process still
   exists, so the import cannot be stale by one lane. A disk pool whose
   legacy bytes are merely measured and uncapped does not enforce until
   they are capped or drained; running lanes are counted at fixed face
   value or the pool waits.
5. **Enforcement, then validate.** Write the pool's enforcement, then
   validate the set equality above against the fence already standing.
6. **Final scan, then release.** Any in-flight or unexplained in-scope
   process sends the procedure back through steps 3 to 5,
   and an unclassifiable one aborts it inside the quiesce, by the rollback
   order below; the quiesce is never released on an import a later scan
   has put in doubt. Otherwise release the hold and the quiesce, last. A
   ticket or lane found afterwards that no grant explains is a failed
   migration, reported, not admitted on trust.

Migration order is then: deploy the ledger and new clients with the fence
absent; run shadow and meet its exit criteria; `memory` by the procedure;
then each disk pool by the procedure, only behind its substrate proofs, token
interface, and surface fence; shrink the unlaned reserve as legacy paths take
grants. Caps are part of the stage change, never a slice of their own that
alters real lanes before shadow exit: before enforcement, canonical slices
are exercised without limits or weights and grant-derived caps run only on
disposable lanes. Existing lanes are never moved or resized by migration;
they finish, and new lanes are born granted, the same drain rule as #2814
wrkslots-image-reservations.

Rollback runs the same quiesce and decisive process scan while the fence
still stands, then unwinds in the order that never opens an old-client
window beside an enforced pool: **enforcement off first**, pool by pool
and disk before memory, then the fence value updated or removed, then the
hold and quiesce released. A scan after the fence moves is inventory, not
a gate, because old clients may then legitimately start on a shadow pool.
Removing the fence first
would admit old clients beside a pool still marked enforced, which is the one
state both directions exist to prevent; after this order, old clients return
only to a pool that is shadow again, on purpose. A rollback never deletes
grant records, sidecars, or lane storage, tokens stay owned and counted as
shadow occupancy, and re-enforcement re-runs the whole procedure, import and
reconciliation included, before it grants anything.

## Open questions, with owners and probes

| Question | Owner | Probe or decision needed |
|---|---|---|
| Profile and pool sizes | host owner | Slice 0 sampler: qgroup referenced at a stated cadence, cgroup peaks at scope stop, cache bytes, per lane kind, with denominators |
| This user's share of a shared host | host owner | Owner-set budget table; the ledger cannot see other users |
| Disk substrate proofs and token interface | wrkslots maintainer | #2814 wrkslots-image-reservations M0 under an owner root word, plus snapshot, ceiling-carrying reserve and raise, close-commit, cancel-unprovisioned, release-proof, commit-fence and owner fence registers |
| Gate fence holes | gate maintainer | Old-checkout fixture: stage key, queued and deferred ticket, invisible hold-waiter, rerun, nested phase, config-path override |
| Wrkslots fence, both editions | wrkslots maintainer | Old-reader fixtures for the stage key, Python and Rust |
| Scratch and standalone-cache fences | scratch and cache maintainers | Old-reader fixtures for non-ignorable keys in their own configs, and each as its components' side-effect owner; the pool stays shadow until both pass |
| Canonical slices, child caps, overhead | wrkslots maintainer | Disposable lanes: weights comparable, limits read back, manager restart, run scope dies and harness survives |
| Memory OOM and escape behaviour | ledger maintainer | Disposable scopes: `oom.group` victim, tmpfs charge, runtime-limit loss, same-uid escape |
| Unlaned hooks | agentctl and gate maintainers | Unslotted and headless placement under the unlaned slice, before memory may leave shadow |
| Start-path ownership | agentctl and wrkslots maintainers | Preflight call shape and revive path, with fence results in hand |
| Ledger tool name and package | ledger maintainer | New-tool obligations; working name `resource-ledger` |
| Protection threshold, tier credits, queue lease | host owner | Shadow and drill data against the 30-minute, 4-hour, and 6-hour defaults |
| Unlaned reserve size and shrink path | host owner | Shadow inventory of unlaned work by kind |
| Evidence allowance and rotation | ledger maintainer | Measured evidence bytes per run kind in shadow |

## Slices, in order, with tests

Reconciliation and the runtime lifecycle come before enforcement, and no slice
puts caps on a real lane before that pool's shadow exit. Slices 0 and 1 are
independent and may proceed in parallel.

0. **Measurements and probes.** The sampler and lane usage collection; fence
   experiments; canonical-slice and child-cap experiments on disposable lanes;
   memory scope probes; the #2814 wrkslots-image-reservations M0 substrate
   proofs proceed in that issue. Tests: old-reader fixtures red before any fence
   code; probe scripts disposable-image only, results recorded with cadence and
   denominators.
1. **Ledger core.** Host config and project mapping, request and grant records,
   the pass with protection decided first, queue leases, config-generation
   sweep, committing against a fake token substrate implementing all six
   operations and the commit-fence registers, claims and intents,
   archive and idempotency, status, audit; no hooks, no enforcement, no real
   sizes — config-driven throughout. Tests: concurrent submits cannot
   overcommit; crash at every transition including inside commit; encumbrance
   drift after selection refuses at the passed ceiling, spending neither
   `cap_bytes` headroom nor the unsold reserve, and returns a request to
   queued; one pass grants several backfill requests serially and a refused
   commit is not retried in its epoch; a requeued request then commits under
   a new attempt and operation ids against its same token ids — a refused
   raise, and a partial commit whose new tokens were cancelled, both
   succeeding rather than replaying the first outcome — where a crash in
   `compensating` resumes the closes and re-presents no positive operation
   itself, and an unproven or superseded close neither requeues nor advances
   the attempt; a second live driver for every pause point — one paused short
   of a never-presented token's `reserve` while the other meets a refusal,
   closes every intent token, requeues, and completes a later attempt, and
   the variant where the requeued request expires, the superseded tombstones
   compacted in both, the stale `reserve` at its old bytes and ceiling then
   refused by the register and recreating nothing, one landing just before
   the close and cancelled by it, a stale `close-commit` after a later
   success cancelling nothing, a stale delta `raise` after a later attempt,
   a delta whose attempt numbers restart admitted by generation over the
   create that minted its token, no generation recreating a token retired by
   cancel or release, and the compare-and-swap loser at apply, compensation,
   and requeue writing no grant or transition of its own and closing only
   the same tuple re-read as `compensating`; two
   concurrent passes whose disk commits interleave cannot grant against
   one `MemAvailable`, the committing request's memory subtracted in full;
   a delta grows its component's one token and a replayed operation
   applies once; an uncapped legacy lane past face
   value adds no headroom; corrupt live record blocks
   by name and corrupt archive blocks nothing; fresh urgent cannot spend a
   protected request's surplus; quota-plus-budget is never protected; a paused
   pool blocks no disjoint pool; an unrenewed queue lease expires and a
   renewed quota-blocked request queues on naming its blocker; budget shrink
   and legacy over-budget grant nothing new; model-checked properties 1, 7, 8,
   and 10 against the shipped algorithm; deterministic answers from identical
   state.
2. **Reconciler and runtime lifecycle, dark.** Pool snapshots and the exact
   mismatch table, committing recovery, claim, intent, launch-record
   integration, adoption and proof of absence, boot id, restore queueing,
   canonical slices without limits or weights, timer, report before action. Nothing here
   refuses or caps real work yet. Tests: crash after scope creation adopts or
   holds, never re-sells; a stale caller paused before its journal write is
   refused by the fence registers after absence was proven and writes
   nothing, one holding the component locks first has its journal found
   and adopted by the replacement rather than conflicting with it, and the
   same pair holds for a scratch entry and a standalone cache's standing
   record under their own owners, a pool with no single owner refusing
   enforcement; identity lost between claim and create
   lock aborts cleanly; the first pass after a reboot voids other-boot runtime
   before summing, with no reconciler run; reboot keeps disk; lengthy
   provisioning keeps its runtime; unverifiable lane never reaped; sidecar with
   no grant becomes an encumbrance, missing sidecar pauses its pool only.
3. **Shadow hooks, inventory, and report.** Create, start, revive, run, gate,
   and unlaned hooks, bounded and fail-open; counterfactual plus forced
   occupancy; independent inventory; sampler; controlled contention drills on
   disposable pools; daily report with denominators and the exit criteria above.
   Tests: a shadow timeout or lock contention never fails or delays real work
   past its bound; work the counterfactual refused still occupies; an
   attributed qgroup is not counted as both occupancy and encumbrance, a stale
   or cap-only snapshot is labelled and counts toward no disk exit, and a
   shadow queue carries no position or protection; a duplicated spool file
   ingests once, two differing payloads for one observation both survive
   to quarantine, and a spooled counterfactual is unverifiable; an `ended`
   before its `started` — same batch, later batch, direct, and uningested
   beyond the general batch when a direct `started` arrives, the case the
   targeted ingestion exists for — resurrects no occupancy and ends no newer
   operation's, a targeted backlog past its bound deferring a direct
   `started` to pending with no occupancy and a later cycle draining it to
   history where the `ended` stands or to confirmed occupancy where none
   does, a pending `started` is confirmed outside the lock and rechecked
   against its `ended` tombstone only after the same targeted ingestion
   completes at application, in-lock spool work staying within the two
   bounds, and no enforced decision waits on
   inventory; bypass paths
   named by inventory; report categories exhaustive on synthetic histories.
4. **Substrate commit, disposable only.** The #2814
   wrkslots-image-reservations token interface consumed end to end, caches inside
   the bound, evidence component, grant-derived memory caps and the unlaned
   slice — all on disposable images and lanes, behind no fence and touching
   no real lane. Tests are that issue's acceptance tests
   plus: shadow-only pool refuses enforcement; extent attestation below N refuses
   at commit; the slice 1 paused-driver cases against the real substrate,
   commit fences surviving its restart and tombstone compaction, a close of
   a never-presented token and a retired token included; deleting qgroup
   counts until `release-proof`; colliding slot names
   across projects stay separate; readback mismatch refuses; the run scope OOMs
   while its harness and a neighbour proceed; evidence allowance spent refuses
   artifacts but records the failure.
5. **Enforcement and fence, per stage.** Only for pools that met shadow exit,
   each by the quiesced procedure: `memory` host-wide with caps and the
   unlaned slice live, then disk pools one at a time behind their proofs and
   surface fences. Tests: old gate and old wrkslots refuse fresh, rerun, and
   nested starts; an invisible hold-waiter and an in-flight create are caught
   by the decisive scan after every fence, an expired hold restarts that
   scan, and a resident old client is not admitted running; an old
   wrkslots or scratch client that starts before its fence, creates, and
   exits is in the import, and one starting after it refuses, so legacy
   import under quiesce and fence misses no lane or entry started in the
   gaps; a dedicated evidence pool
   enforces beside a shadow lane pool and the fence list is a set equality;
   stage and pool mismatch refuses; env override read past by new code and
   named for old; rollback turns enforcement off before the fence moves and
   leaves records, tokens, and storage intact.
6. **Reclaim, scratch, and evidence policy.** Ordered reclaim with dry run and
   claimed deletions; #2940 scratch-ttl-reservations draws on a pool once its
   substrate implements the token interface, it stands as its entries'
   side-effect owner, and its own fence experiment passes; failure policy
   honoured. Tests:
   identical plans from identical state; custody proof at every work-holding
   rung; target met stops the walk; live and held lanes untouchable.
7. **Retire the old checks.** Gate host memory floor for granted work,
   create-time floors for enforced pools, dagrun admission inside grants, unlaned
   reserve shrunk as paths migrate. Tests: each removal shown red first on a case
   the ledger now covers; writers-outside table empty before floor protection
   retires.

## What blocks code now

Less than a first draft of this design claimed, and the correction matters
because withholding the wrong slice is its own delay. Unknown sizes do not
block a config-driven pure scheduler — they block believing its answers.
Unrun disk probes do not block opaque pool eligibility or a fake token
substrate — they block enforcing a pool. Unproven fences block integration and
stage changes, not arithmetic. What genuinely blocked slice 1 was the set of
decisions this revision makes: which sum is the disk authority and how a grant
commits against it, whose lock and root, what protection restrains, what a
request is as against a grant, and what must be durable before a side effect.
A scheduler written before those were settled would have encoded the wrong
answers in its record shape.

So: slice 0 measurement and probes should proceed now, and ledger core can
follow these amendments without physical proofs, final sizes, or fence results.
Shadow hooks and enforcement stay withheld, rightly — hooks need start-path
ownership and a core to call, enforcement needs shadow exit, substrate proofs,
the token interface, and the unlaned hooks. No code accompanies this commit
because the amendments themselves get a cold delta review next; that review,
not a missing measurement, is the gate on slice 1. The defaults stated here —
30-minute protection, 4-hour urgent credit, 6-hour queue lease, 15-minute claim
and attach deadlines, 60-second sampler — are stated so shadow data can overrule
them.
