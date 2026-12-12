# Deterministic resource provisioning

Issue: #2998 deterministic-resource-provisioning. Status: design, no code.
The last section names exactly what blocks the first code slice.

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

- **The command is a ledger, not a new fleet tool, and its state extends the
  gate admission root.** A standalone tool with its own state directory would
  be a fourth admission domain that cannot see gate runs. What is justified
  is one host-installed writer program (working name `resource-ledger`)
  because its clients run from different checkouts and editions; its state
  is not new territory.
- **Grants do not expire with the lane unit.** A slot is created unbound, a
  harness restarts, a host reboots, and background children can outlive the
  harness in the same scope. Disk must survive all of that and must never be
  auto-deleted. One grant therefore carries a persistent disk component and
  a boot-scoped runtime component, with different expiry rules.
- **The free-space floor demotes to a guard for outside writers.** A floor
  measured at admission reserves nothing and stops no in-flight writer. For
  a fully allocated disk pool it is not even consulted; the pool arithmetic
  is the reservation. It remains only as the physical headroom condition for
  memory and for pools that are not yet enforcement-eligible.
- **Queue is a real third answer.** Grant-or-refuse alone forces callers to
  poll and lets a later small request leapfrog forever, which is exactly the
  dagrun admission behaviour today (`py/dagrun/admission.py:745`).

## Existing domains, and the reuse decision

There are three admission domains and two audit logs today, and none reserves
disk.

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
  does not subtract reserved-but-unallocated bytes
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

**Decision: extend the gate domain; do not build a second ledger.** The gate
root is the only durable per-user state with a queue, fairness precedent,
and a lock every gate already takes. Grants are a new collection,
`grants/<grant-id>.json`, under the same `admission.lock`. Not `runs/`:
anything there counts as a slot and blocks exclusives
(`scripts/gate.py:4022`). Dagrun's ledgers are absorbed by rule rather than
migrated: work inside a grant does not use dagrun admission at all (below),
and its exact-core reservation stays a timing tool, not a provisioning one.

What cannot be reused is the lifetime model. A gate ticket is a live process
polling for itself, and death is release. A lane grant outlives processes,
reboots, and logouts, so it needs durable identity, a state machine,
idempotent provisioning, and a reconciler. Dead-pid reaping, safe for
memory, is destructive for disk and is not inherited.

### File per grant, not SQLite

State is dozens to hundreds of records, every writer already serializes on
the gate flock, and the design's transitions are deliberately single-record:
a request is one file whose state field moves from queued to granted to
active, so there is no queue-to-grants move to make atomic. A scheduling pass
that grants several requests persists each grant, with file and directory
fsync, before computing the next against it; a crash mid-pass leaves earlier
grants durable and later requests queued, and the sum invariant holds at
every prefix. That is the whole transaction requirement, and atomic rename
per record (`scripts/gate.py:1131`, with directory fsync made unconditional
for grants) meets it.

SQLite would buy multi-record transactions and constraints the design does
not need, at real costs. Clients are a per-checkout Python script, a packaged
Python tool, and a Rust binary; a database file invites each to open it
directly, where schema versions skew and a migration run by one checkout
breaks another. A corrupt database blocks everything with no per-record
repair, while a corrupt grant file blocks new grants by name and leaves every
other record readable. And the flock would still be required, to coordinate
with gate tickets, so SQLite's own locking would be a second lock to reason
about. The established fail-closed rule is kept: an unusable grant record
blocks all new grants until a person repairs it, as an unusable `runs/`
record does today (`scripts/gate.py:3881`). If record counts or lock hold
times ever outgrow directory scans, the escape is an index file rewritten
under the same lock, not a database; shadow mode measures lock hold time so
that day is visible before it arrives.

One inherited cost needs naming: the gate recomputes its owner streak from
the whole unbounded history on every poll, under the lock
(`scripts/gate.py:3814`). The ledger takes the same lock, so its decision
latency includes that scan. Persisting the streak is slice 0 work if shadow
latency shows it matters; the ledger itself reads only `grants/` and never
history.

### One writer, versioned protocol

Only the host-installed ledger command writes `grants/`. Callers (wrkslots
create and run, agentctl preflight, the gate, the scratch tool) invoke it
with a JSON request carrying a protocol version and read a JSON answer. This
is what makes mixed versions tractable: there is one scheduler, at one
version, and an unknown protocol version refuses by name instead of being
misread. Per-checkout code never reimplements the fit arithmetic. The price
is a subprocess per decision, which is nothing beside slot creation, and a
new top-level tool's obligations (related work, help, validation routing) in
its implementation slice.

Lock discipline for callers: nobody invokes the ledger while holding
`admission.lock`, and the ledger invokes no caller. In-lock work is bounded
and local: read `grants/`, read the pool config, read `/proc/meminfo`,
`statvfs` on named pools, and `memory.current` for attached runtime grants.
No subprocess, no `systemctl`, no directory walks, no privileged helper.
Provisioning (subvolumes, mounts, slice properties) happens after the grant,
outside the lock, against the grant id.

## Pools, profiles, and declared sizes

A **pool** is one scarce thing on one host, for one user: the memory pool,
and one disk pool per enforcement substrate (one reservation image, one
evidence quota, one scratch image). Per-user is a real limit, not a detail:
none of the existing domains sees another user, so a pool budget is this
user's owner-set share of the host, never the physical total, unless the
host is exclusively theirs. Two users' budgets summing past the host is an
owner configuration error the ledger cannot see; the headroom condition is
the only guard, and the design says so rather than claiming host-wide
determinism.

Pools and profiles live in one new sibling host file,
`~/.local/etc/agent-utils/resource-pools.toml`, following the established
skew rule that new host keys never join a file older checkouts parse strictly
(`scripts/gate.py:726`). Unknown keys, unknown schema versions, and
non-positive sizes refuse by name. Shape, with invented sizes shown only to
fix the format:

```toml
schema = 1

[pools.memory]
kind = "memory"
budget_bytes = 0          # this user's share, host reserve already removed
unlaned_reserve_bytes = 0 # never sold to lanes; legacy unlaned gates draw here

[pools.lanes]
kind = "disk"
substrate = "reservation-image"  # or "shadow", see enforcement eligibility
budget_bytes = 0                 # at most allocated bytes minus metadata reserve
metadata_reserve_bytes = 0

[pools.evidence]
kind = "disk"
substrate = "evidence-quota"
budget_bytes = 0

[profiles.standard]
memory_bytes = 0
disk = { lanes = 0, evidence = 0 }  # worktree and caches together, see below
cpu_weight = 100
tasks_max = 8192
```

A **profile** is the whole contract. A request names a profile, an owner, a
tier, and the lane identity; it does not name bytes. Custom bytes are how
declarations creep back in, so a lane that needs different numbers gets a
named profile in the host file, where a person can see it. Profiles needed
at minimum: small, standard, and heavy lanes; a run profile for validation
and scheduled runs; a coordinator profile for standing lanes. The grant
copies the expanded bytes plus the profile name and a hash of the config it
was read from, so editing the host file never silently resizes an existing
lane.

Three sizing rules are fixed now, even though the numbers are not:

- **Caches are inside the disk number.** A profile whose disk covers the
  worktree while the build cache grows unbounded beside it is the current
  defect with better paperwork. Either the cache root moves inside the
  lane's bound, or it is a named component of the same grant on its own
  pool. Shared caches are their own standing grants, as #2814
  wrkslots-image-reservations already designs.
- **Tmpfs is memory.** A tmpfs writer is charged to the cgroup, so private
  temp space is part of `memory_bytes`, not a disk line.
- **Sizes come from measured peaks, then stop being estimates.** Qgroup
  referenced peaks and cgroup memory peaks per lane kind, collected in slice
  0, set the initial profiles. After that a profile is a contract: a lane
  that exceeds it fails inside its own grant by name, and the answer is a
  bigger named profile, not a p90 recalculated at admission. The gate's
  p90-of-everything need (`scripts/gate.py:3105`) is not inherited.

No profile numbers appear in this plan because the peak measurements do not
exist yet. Inventing them would give shadow mode nothing true to test.

## The algorithm

Every decision is one scheduling pass under `admission.lock`, run
opportunistically on submit, release, cancel, status, and reconcile. There
is no daemon; a caller that waits re-runs the pass on a bounded poll, and a
release grants queued requests in the same pass that frees the bytes, so a
freed pool is never left idle beside a fitting queue.

For each pool, `free = sellable budget - sum(granted components)`, where the
memory pool's sellable budget is its budget minus the unlaned reserve and
every other pool's is its budget. Queued requests
hold nothing. Granted-but-unclaimed, provisioning, active, orphaned, and
releasing components all count at face value until their release is proven;
a deleting or stale disk object counts until it is gone, the same rule #2814
wrkslots-image-reservations applies to qgroups. Unknown bytes refuse: a
grant whose size cannot be read is an unusable record, not a zero.

A request is **admissible** when all of the following hold, and the answer
names each condition that failed:

1. **Budget, per pool.** Requested bytes at most free bytes in every pool
   the profile draws on, disk and memory together. This is the deterministic
   condition: it depends only on the ledger.
2. **Headroom, memory only.** `requested <= MemAvailable - unallocated -
   floor`, where `unallocated` is the sum over runtime grants of granted
   minus cgroup `memory.current` (a reserved-but-unattached grant counts in
   full; an unreadable cgroup counts in full), and `floor` is the configured
   memory floor. Subtracting unallocated reservations is the fix for the
   dagrun double-count (`py/dagrun/admission.py:683`). Headroom is a guard
   against writers outside the ledger; it is read in-lock, it can only delay
   a grant, and it is never the reason a sum invariant holds. A fully
   allocated disk pool has no headroom condition: its bytes already exist,
   and consulting host free space would double-count them. A disk pool that
   is not fully allocated is not enforcement-eligible at all (below), so its
   headroom is a shadow observation, not a gate.
3. **Quota.** The owner's granted totals plus this request stay within the
   owner's per-pool quota and lane count, when configured.
4. **Protection.** The request does not consume protected surplus (below).

Answers:

- **GRANT** when admissible now. The component is persisted before the
  answer is returned.
- **QUEUE** when the request could fit a drained pool and quota but not now.
  The answer carries queue position, the blocking pools, the shortfall per
  pool, and the grants ahead of it by id and owner.
- **REFUSE** when it can never fit or cannot be understood: larger than a
  pool budget or the owner's whole quota, unknown profile or pool, malformed
  config, unusable record present, protocol mismatch, a duplicate lane
  identity carrying a different request, or an enforcement request against
  a shadow-only pool. Refusals are not persisted as grants; they go to the
  audit log with the numbers.

Every answer is JSON first and prose second, so callers never parse text:

```json
{"decision": "queue", "grant_id": "...", "position": 3,
 "pools": {"memory": {"requested": 0, "free": 0, "budget": 0, "shortfall": 0},
           "lanes":  {"requested": 0, "free": 0, "budget": 0, "shortfall": 0}},
 "blocked_by": ["memory.budget"], "ahead": ["<grant-id>"], "protected": false}
```

Waiting is the caller's choice: `--wait SECONDS` polls the pass until grant
or timeout, and a timeout leaves the request queued, holding its place,
unless the caller cancels. Nothing waits forever by default, and no wait is
exempt from its timeout the way gate deferral and memory waits are today
(`scripts/gate.py:4793`).

### Who requests what

- **New lane:** disk and runtime together, atomically, before provisioning.
  The hook is wrkslots create, inside its locked commit after the existing
  cap and floor checks and before journaling (`py/wrkslots/cli.py:56396`),
  with the create `operation_id` as the idempotency key and the grant id
  stored in the journal and active record. `register`, `import-existing`,
  image `grow`, and cache-root creation take the same path or remain named
  bypasses; `grow` is a request for the delta, granted or refused, never a
  silent ceiling raise (`py/wrkslots/slotimage.py:2074`).
- **Existing lane, restart or revive:** the runtime component only. The disk
  is already owned and is verified, not re-bought. Agentctl preflight asks
  before creating the agent record or pane, so refusal surfaces to the
  caller rather than inside a pane (`rs/agentctl/src/subagents.rs:12379`);
  `wrkslots run` is the backstop choke point that verifies an active grant
  and derives slice properties from it before placing any process
  (`py/wrkslots/imagecmd.py:2576`). Extra runs join the lane grant; they
  never duplicate it.
- **Gate inside a lane or run grant:** no new host grant. The lane's
  `MemoryMax` and disk quota already bound it; the gate keeps count and
  exclusivity, drops the host memory floor check, and instead names the
  lane grant when a declared need exceeds the lane's remaining bytes.
  Dagrun inside a grant is handed `--max-mem` from the grant and does not
  use its own admission, so nothing double-reserves.
- **Unlaned legacy work:** draws only on the configured unlaned reserve,
  which is never sold to lanes. This partition is what avoids making gate
  count and lane memory atomic across two schedulers, and its size is the
  explicit price of legacy paths. Shrinking it to zero is a migration goal,
  not a day-one claim.
- **Scheduled and validation runs:** run-profile grants, deferrable tier by
  default, released when the run reservation is torn down.

## Fairness, backfill, and starvation

Strict FIFO on a vector gives head-of-line blocking by one huge lane;
unbounded backfill starves that lane forever. Lease durations are unknown,
so backfill against estimated end times, the cluster-scheduler classic, is
not available. The policy here is bounded priority plus aged protection, and
every constant is host configuration with a stated default.

- **Tiers are time credits, not ranks.** Effective time is `queued_at`
  minus the tier credit: urgent 4 hours, normal zero, deferrable minus
  2 hours, by default. Requests sort by effective time, then `queued_at`,
  then grant id, so the order is total and deterministic. A normal request
  that has waited 4 hours outranks a fresh urgent one. Priority can move a
  request forward by at most its credit; it can never make age irrelevant,
  which is the defect in the gate's tier blocking (`scripts/gate.py:4039`).
  Urgent requires a reason string, recorded in the grant and the audit log,
  as owner priority does today.
- **Backfill until protection.** A pass walks the sorted queue and grants
  every admissible request, skipping blocked ones, while no blocked request
  is protected. A request becomes protected after 30 minutes queued by
  default. From then on, the oldest protected blocked request owns the
  bytes it is waiting for: a later request may grant only from surplus,
  `max(0, free - protected_request)` per pool. Freed bytes therefore
  accumulate toward the protected request instead of being re-sold, and it
  grants as soon as enough holders release, regardless of what arrives
  later. Only the oldest protected request reserves surplus this way;
  protecting all of them at once would partition the pool into unusable
  fragments. The mechanism has precedent in the gate's deferral bypass
  (`scripts/gate.py:4015`); the protection rule is what that bypass lacks.
- **Per-owner quotas.** An owner is the requesting coordinator or service,
  required on every request. Quotas cap granted bytes per pool and lane
  count per owner. A request larger than the owner's whole quota refuses; a
  request blocked only by its owner's current holdings queues, never becomes
  protected, and never blocks other owners. Urgent tier does not raise a
  quota. Quotas are how one busy coordinator is kept from converting the
  whole host into its queue.
- **No preemption.** A granted component is never taken back to satisfy a
  queue, urgent included. Reclaim (below) is a separate, explicit,
  custody-checked operation, never a side effect of admission.

Starvation is then bounded by construction, under one honest assumption:
holders eventually release, or are reclaimed by the TTL rungs. A request's
wait is at most its protection threshold, plus the time for enough granted
components to release, plus the protected requests ahead of it. New arrivals
cannot extend it.

## Lease identity, expiry, and recovery

A grant id is a UUID minted by the ledger. Uniqueness is enforced in-lock on
(host, canonical project identity, slot type, slot, generation) for lane
grants; slot names are never reused within a project and generation fences
incarnations (`py/wrkslots/cli.py:52254`, `py/wrkslots/cli.py:56837`).
Ordinary owner transfer does not bump generation, so the grant transfers
with the slot and records the new owner; rename, reopen, and supersede bump
it (`py/wrkslots/cli.py:58749`), and a generation bump without a matching
grant transfer orphans the old grant by name rather than guessing. The
create `operation_id` is the idempotency key for provisioning, not the lease
key: a retried create with the same operation id returns the same grant.

States, per grant, with the runtime component tracked inside it:

    queued -> granted -> provisioning -> active -> releasing -> released
                  |            |            |
                  +-> cancelled+-> orphaned +-> orphaned
    runtime: none -> queued -> reserved -> attached -> none

- **Granted** carries a claim deadline (15 minutes by default). Nothing has
  been provisioned, so an unclaimed grant releases cleanly and the next pass
  re-sells the bytes.
- **Provisioning** carries a longer deadline and the journal operation id.
  Expiry here does not release: storage may half-exist. The grant orphans,
  its bytes keep counting, and the reconciler resolves it against the
  wrkslots journal, which already retains interrupted creates for recovery
  (`py/wrkslots/cli.py:56404`).
- **Active disk** has no expiry of its own. Lane heartbeat TTL and its
  warn, alarm, stop, teardown ladder stay wrkslots policy
  (`py/wrkslots/cli.py:35252`, #1293 wrkslots-ttl-escalation-teardown); the
  ledger learns of teardown as a release request after custody is settled.
  An orphaned or unverifiable disk grant stops new admissions against itself
  and is reported in every status until a person or a custody-proven reclaim
  resolves it. It is never auto-deleted, at any age.
- **Runtime reserved** but unattached expires in 15 minutes by default, so a
  failed launch does not hold memory. **Attached** records boot id, scope
  unit, systemd invocation id, and cgroup path, the incarnation identity
  wrkslots already models (`py/wrkslots/cli.py:1919`); a unit name or pid
  alone is never identity, and process identity
  (`py/wrkslots/cli.py:1898`) is liveness evidence, not the lease key.
  Runtime releases only when the scope is proven absent or empty, not when
  the harness dies, because background children can retain the scope.
- **Reboot** is detected by boot id. Runtime components from another boot
  are void by construction and return to none; disk components are
  untouched; restore re-requests runtime per lane, in queue order, instead
  of reviving everything at once and discovering the sum afterwards.
- **Crash of the ledger or a caller** needs no special case: the flock dies
  with the process, records are whole-file atomic renames, and every
  transition is idempotent under its grant id and operation id.

The reconciler is a ledger subcommand, run by a user timer and safe to run by
hand: it compares grants against wrkslots active, archive, and journal
state, agent records, boot id, and scope invocations, and emits a report
before it changes anything. Absence of a pane is not proof a grant is free,
because failed launches retain records (`rs/agentctl/src/subagents.rs:12508`).
It never reaps a held, live-owner, or unverifiable lane. Its automatic
actions are exactly the safe ones: expire unclaimed grants and unattached
runtime, void other-boot runtime, orphan what it cannot verify.

## Disk: the hard-cap reality

No current mechanism is a deterministic disk reservation, and this design
does not pretend the ledger changes that. A ledger sum is sound only when it
is at most physically allocated bytes minus a filesystem reserve, every
writer is inside a cap, and sharing escapes are closed.

- **Sparse is not reserved.** Per-slot ext4 images and the btrfs worktrees
  image are sparse files created by `truncate`; the guest hard-stops at its
  ceiling, but ceilings sum past the host, so host exhaustion can arrive
  first, possibly as I/O errors across an image rather than a clean refusal.
  Chunked `fallocate` under a sparse device does not fix it: a byte count is
  not a position, and guest discard punches holes below any admitted sum.
  The reservation primitive is full allocation of `[0, N)` before formatting,
  `nodiscard`, loop-queue discard off, trim refused except in a shrink.
  That is precisely the #2814 wrkslots-image-reservations design, and this
  issue consumes it rather than restating it: a disk pool is
  enforcement-eligible only when it names a substrate that has passed that
  issue's proofs, and admission also refuses unless the image's allocated
  blocks, verified by extent flags rather than `st_blocks` alone, still
  cover N.
- **Simple quotas bound new allocation, not logical footprint.** Extents are
  charged to the first allocator; a reflinked or snapshotted neighbour file
  costs the recipient about nothing until copy-on-write, and the original
  keeps the charge after deleting its copy. A nested subvolume gets its own
  unlimited qgroup. For host protection this is acceptable if unexpected
  subvolumes are refused or a level-1 qgroup verifiably auto-inherits, and
  if fairness claims exclude shared bytes. The design makes no per-lane
  logical-footprint claim, enables quotas only on fresh images, and treats
  the bound as unproven until the gated root proof passes; the measured
  enforcement in tree today is full qgroups on a small test image, and the
  real-loop test never writes past quota
  (`py/wrkslots/tests/test_worktrees_image.py:3377`).
- **Ext4 is the simple true ceiling** — guest size includes metadata, no
  compression, reflink, or snapshots, separate inode exhaustion — at full
  physical cost, a mount per lane, and offline shrink. Fully allocated plus
  `nodiscard`, it is the most deterministic per-lane object and stays the
  fallback if quota probes fail. XFS project quotas avoid the nested escape
  but have zero implementation here and unverified reflink charging; they
  are a related-work line, not a candidate for version one.
- **Writers outside caps are enumerated, not assumed away.** Caches, shared
  object stores, temp space on the same device, unboxed service state, and
  the unlaned reserve each appear in status with bytes, as bounded,
  measured, or floor-carried. Floor protection retires only when that table
  empties, per #2814 wrkslots-image-reservations.

Probes still needed, all on disposable images and most needing root: simple
quota over-quota error shape, nested subvolume and level-1 inheritance,
snapshot, reflink, and copy-on-write charging, inline data and many-small-
files metadata, delete-return lag, limit persistence across remount and
boot; full `fallocate` through format, mount, trim attempt, and grow, with
copy-on-write and reflinked backing files as negative controls; host-full
behaviour on disk-backed guests and metadata reserve sizing. These are the
#2814 wrkslots-image-reservations M0 proofs; this design adds no second set.

**What shadow can claim before the probes:** that the arithmetic, queueing,
fairness, and latency are right, that profile sizes fit observed peaks, and
that the inventory of lanes is complete. It cannot claim any lane was or
would have been physically bounded, and shadow reports must label disk pools
shadow-only so a green week is never read as a substrate proof.

## Memory, CPU, and evidence

`MemoryMax` is a ceiling, not a reservation: it counts anonymous memory,
page cache, and tmpfs, and exceeding it invokes the OOM killer inside the
unit. Deterministic availability comes from the sum, so version one makes
the granted bytes and the maximum the same number, and admission keeps
`sum(admitted MemoryMax) + unlaned reserve <= memory budget`, where the
budget is this user's share of RAM with the host reserve already removed.
There is no separate burst limit above the grant. That costs utilization —
idle granted memory is not re-sold, and a lane cannot borrow a neighbour's
headroom for page cache — and the cost is accepted openly, because a burst
limit is exactly where "guaranteed" quietly becomes "usually". If shadow
data shows the cost is large, a later design can split request from limit
with the numbers in hand; it may not do so by drift.

Enforcement follows the proven dagrun pattern, applied per lane:
`MemoryMax` from the grant, `MemorySwapMax=0` (swap would turn a memory
grant into thrash plus disk draw), no `MemoryHigh` (reclaim throttling
creates spurious pressure), `memory.oom.group=1` on run scopes so an
offender dies whole rather than leaving a crippled process tree, and live
readback of the properties after applying them. Readback matters: slice
limits today are runtime-applied with exit-code checking only, omitted keys
are not cleared, and removing a limit can leave the runtime value in place
(`py/wrkslots/sandbox.py:745`). An aggregate slice cap is a backstop only,
never the mechanism, because an aggregate OOM picks a victim by badness and
can kill an innocent lane. `MemoryMin` and `MemoryLow` are not used: they
protect from reclaim, they do not preallocate, and their behaviour under
this delegation is unverified.

Two slice defects are prerequisites, not polish. Slices must root at one
canonical user slice instead of nesting under the caller's enclosing slice,
or different launch contexts create different aggregates and CPU weights
stop being comparable (`py/wrkslots/sandbox.py:633`). Slice names must carry
the project identity, or identical slot names across projects share limits
last-writer-wins (`py/wrkslots/sandbox.py:676`). The same-uid escape — a
process asking the user manager for a scope outside the box — remains an
accident boundary, as documented today (`py/wrkslots/sandbox.py:218`); the
ledger is cooperative infrastructure for one user's lanes, not a security
boundary, and status should report scopes it does not own rather than claim
they cannot exist.

**CPU shares fairly and is not admitted.** Each profile carries a
`CPUWeight`; lanes under the canonical slice share contended CPU in
proportion, and an idle lane's share is used by others, which is the point.
A profile may also carry a `CPUQuota` ceiling for lanes that must not take
the host even when it is free, but quotas are caps, not guarantees, and no
CPU sum is checked at admission. Lane count is bounded indirectly by disk
and memory, gate count and exclusivity still bound heavy concurrency, and
exact-core reservation stays a dagrun timing tool inside an exclusive gate.
If CPU ever needs to be scarce, it becomes a pool like the others; nothing
in the record shape prevents it.

**Evidence is excluded from the lane and bounded anyway.** Registry,
journals, ledger, logs, and run evidence live outside lane quotas, on the
evidence pool, with a per-grant evidence allowance from the profile and
artifacts admitted before they are copied in. Exclusion without a quota
would make evidence the leak; a quota without a reserved minimum would let a
lane at its disk limit fail to record its own failure. The evidence pool
therefore keeps headroom that is never sold, rotates logs within the
allowance, and refuses artifact copies by name when the allowance is spent.

## Failure policy and last-resort reclaim

What happens on failure is configuration with safe defaults, chosen per pool
in the host file, never an agent's judgement at 3 a.m.:

- `on_orphan = "leave"` (default) or `"reclaim-if-custody-proven"`: an
  orphaned disk grant is reported and held, or reclaimed only when custody
  proof below passes in full. Unverifiable is always leave.
- `on_provisioning_failure = "leave"` (default) or `"rollback"`: keep the
  half-provisioned state for recovery, or roll back through the journal.
  Rollback never deletes storage the journal does not name.
- `on_memory_oom = "leave"` (default) or `"stop-lane"`: the scope's OOM is
  recorded against the grant either way, so profile sizing sees it.
- Caches and scratch default the other way, reclaim first: they are
  reproducible, and #2940 scratch-ttl-reservations entries carry their own
  TTL and purpose.

Reclaim is an explicit command with a dry-run plan, a named target in bytes,
and a fixed order. It stops as soon as the target is met, and it refuses to
improvise past the last rung:

1. Expired scratch reservations, oldest expiry first.
2. Build caches of stopped lanes and completed runs, largest first.
3. Completed run reservations whose evidence copy is recorded.
4. Lanes past the teardown rung of the heartbeat ladder, rescue first,
   through the existing teardown path (#1293
   wrkslots-ttl-escalation-teardown), never around it.
5. Stop. Report the shortfall and the grants that hold the bytes.

Within a rung the order is total (expiry or size, then grant id), so two
runs on the same state plan identically. Custody-safe means, for anything
that ever held work: owner released or proven dead, no hold, generation
match, dirty and unpushed state rescued and read back, scope proven absent
or empty. A live, held, dirty-unrescued, or unverifiable lane is never a
reclaim candidate at any rung, and admission never triggers reclaim
synchronously; a queued request may report reclaimable bytes by rung so a
person or a timer can decide to run it. That separation keeps deletion off
the provisioning critical path and out of the admission lock.

## Shadow mode

Version zero changes nothing. The same hooks that would request a grant
instead submit a shadow request: the ledger runs the real pass against
shadow grants, records the decision and numbers, and the current admission
proceeds exactly as today. Shadow grants are released when the real lane or
run ends, by the same hooks, so the shadow ledger tracks reality rather
than an alternate history in which refused lanes never existed. That choice
is deliberate and its bias is stated: shadow answers "what would the ledger
have said, given what actually ran", not "what would have run".

Recorded per decision, with denominators: request kind, profile, owner,
tier; ledger decision and numbers; actual outcome; decision latency and lock
hold time; pool free and granted before and after; and, at release, observed
peaks (qgroup referenced, cgroup memory peak, cache bytes) beside the
profile. Recorded per day: inventory coverage (lanes and runs seen by hooks
against lanes and runs that exist), unclassified or unknown-bytes records,
host exhaustion and OOM events and whether the ledger had queued or refused
the work involved, and writers-outside bytes by row.

A week is a minimum, not a deadline. Enforcement for a pool requires all of:

- At least seven consecutive days and at least 100 shadow decisions
  including every request kind that pool serves; low volume extends the
  shadow, it does not lower the bar.
- Inventory coverage complete: every lane and run that existed was seen by a
  hook or named as a bypass with an owner. Zero unclassified records.
- Every disagreement between ledger and actual outcome categorized: profile
  too small, pool too small, legacy bypass, outside writer, or ledger bug.
  Zero unexplained, zero ledger bugs open.
- No shadow-caused failure or measurable delay of real work; decision
  latency p99 under one second, lock hold p99 reported beside it.
- Profile sizes re-derived from observed peaks and the changes, if any,
  written into the host file with the shadow report cited.
- For disk pools, the #2814 wrkslots-image-reservations substrate proofs
  passed for that substrate. A green shadow week never substitutes.

## Invariants worth model checking

The scheduler and state machine are small enough to model, and the
properties below are stated to be checkable, in TLA+ or an equivalent,
against interleaved submit, release, expire, crash, and reboot actions.
Crashes are modelled as losing any suffix of un-fsynced writes; the design
fsyncs before answering, so an answered grant is never in that suffix.

Safety:

1. For every pool, at all times, the sum of components in granted,
   provisioning, active, orphaned, and releasing states is at most the pool
   budget. For memory, that sum plus the unlaned reserve is at most the
   memory budget.
2. A component's bytes change only by a granted delta request; no transition
   resizes a grant silently, and config edits affect only future grants.
3. At most one non-released grant exists per lane identity, and at most one
   runtime component per grant is reserved or attached.
4. No disk component reaches released except through releasing with a
   custody record; expiry, orphaning, reboot, and reconciliation never
   release disk.
5. Runtime attached implies its boot id is the current boot and its disk
   component is active; reboot makes every runtime component none.
6. A refused or malformed request changes no grant; an unusable record
   blocks new grants and changes nothing else.
7. Backfill never grants bytes inside a protected request's reserved
   surplus, and a quota-blocked request is never protected.
8. Every answered GRANT is durable before the answer: after any crash, the
   grant exists with the answered bytes.

Liveness, under the assumptions that granted components eventually release
or reach a reclaim rung, the reconciler runs periodically, and arrivals are
finite in any bounded interval:

9. Every queued request eventually grants, cancels, or is refused by a
   config change that names it; in particular a protected request grants
   once enough components ahead of it release, whatever arrives later.
10. Every granted-but-unclaimed and reserved-but-unattached component
    eventually releases; every orphan is eventually reported.

Properties 1, 7, and 9 are the ones prose most often gets wrong, and they
should be modelled first, with the pass algorithm transcribed rather than
paraphrased.

## Migration and the version fence

Every slot runs its own checkout's gate, and old clients ignore `grants/` and
new fields exactly as they ignore priority today (`scripts/gate.py:332`).
Determinism therefore needs old clients to fail closed on something they
already parse strictly, per surface, or the fence is a hope.

Candidate fences, to be proven by experiment before any is relied on:

- **Gate:** a top-level key in the blackout config file, for example
  `resource_ledger = "required"`. Current gate code refuses every start when
  that file holds anything but blackout tables (`scripts/gate.py:1021`), and
  it loads the file before honouring the blackout override
  (`scripts/gate.py:4459`), so the override is not a bypass. New gate code
  understands the key. Known holes to close or accept by name: a ticket
  already queued when the fence is set loaded its config earlier, so the
  queue drains before the fence is set; an environment variable can point an
  old client at a different blackout file, which is an intentional act by
  the same user, and a gate inside a lane is bounded by the lane's caps
  whatever it believes. The slots file is not a fence: unknown keys there
  only cap at one (`scripts/gate.py:736`). The admission hold is not a fence
  either: it is checked only before preflight, and its release command would
  remove the fence as a side effect.
- **Wrkslots:** a non-ignorable project config key, the mechanism #2814
  wrkslots-image-reservations already designs for its reservation image,
  deployed build-before-key. Old editions must refuse naming the key; whether
  every deployed edition and both language editions actually do is an
  experiment, not an assumption.
- **Agentctl:** no fence of its own in version one. It reaches lanes through
  wrkslots shell-command and run, so the wrkslots choke point refuses an
  ungranted start whoever asked. Unslotted and headless launches are unlaned
  work by definition and draw on the reserve or a standing grant; they are
  named in status, not silently exempt.

Migration order: deploy the ledger and new clients with the fence absent;
run shadow; inventory existing lanes as legacy grants at face value (caps as
configured, caches as measured, unknown bytes named, never zero) — if the
legacy sum exceeds a budget, no new grants on that pool until it drains, and
the status says so instead of fabricating a fit; drain the gate queue; set
the fence pool by pool, memory first, disk only behind its substrate proofs;
shrink the unlaned reserve as legacy paths take grants. Existing lanes are
never moved or resized by migration; they finish, and new lanes are born
granted, the same drain rule as #2814 wrkslots-image-reservations.

Rollback is removing the fence key and the hooks' enforcement flag, in that
order, leaving grants readable. A rollback never deletes grant records or
lane storage.

## Open questions, with owners and probes

| Question | Owner | Probe or decision needed |
|---|---|---|
| Profile and pool sizes | host owner, with wrkbox | Slice 0 peak measurements: qgroup referenced, cgroup memory peak, cache bytes, per lane kind, with denominators |
| This user's share of a shared host | host owner | Owner-set budget table; ledger cannot see other users |
| Disk substrate proofs | wrkslots maintainer | #2814 wrkslots-image-reservations M0, under an owner root word |
| Gate fence holes | gate maintainer | Old-checkout fixture: fence key, queued ticket, config-path override, nested gate |
| Wrkslots fence, both editions | wrkslots maintainer | Old-reader fixtures for the config key, Python and Rust |
| Canonical slice root and names | wrkslots maintainer | User-manager experiment: weights comparable, limits read back, manager restart |
| Memory OOM and escape behaviour | wrkbox | Disposable scopes: `oom.group` victim, tmpfs charge, runtime-limit loss, same-uid escape |
| Start-path ownership | agentctl and wrkslots maintainers | Decide preflight call shape and revive path once fence results exist |
| Ledger tool name and package | wrkbox | New-tool obligations; working name `resource-ledger` |
| Protection threshold and tier credits | host owner | Shadow queue data against the 30-minute and 4-hour defaults |
| Unlaned reserve size and shrink path | host owner | Shadow inventory of unlaned work by kind |
| Evidence allowance and rotation | wrkbox | Measured evidence bytes per run kind in shadow |

## Slices, in order, with tests

0. **Measurements and probes.** Lane peak collection; fence experiments;
   slice canonicalization experiment; memory scope probes; the #2814
   wrkslots-image-reservations M0 substrate proofs proceed in that issue.
   Tests: old-reader fixtures red before any fence code; probe scripts
   disposable-image only, results recorded with denominators.
1. **Ledger core.** Host config parsing, grant records, the pass, submit,
   cancel, release, status, audit; no hooks, no enforcement. Tests:
   concurrent submits cannot overcommit; crash at every transition;
   unusable record blocks by name; fairness, protection, quota, and tier
   credit cases; model-checked properties 1, 7, and 9 against the shipped
   algorithm; deterministic answers from identical state.
2. **Shadow hooks and report.** Create, start, revive, run, and gate hooks
   in shadow; daily report with denominators. Tests: shadow failure never
   fails or delays real work; bypass paths named in coverage; report
   categories exhaustive on synthetic histories.
3. **Canonical slices and memory caps.** One slice root, project-carrying
   names, grant-derived `MemoryMax`, swap zero, weights, readback, opt-in
   per project. Tests: colliding slot names across projects stay separate;
   omitted or stale runtime limits are cleared; readback mismatch refuses;
   OOM dies inside the lane while a neighbour proceeds.
4. **Disk enforcement, consumed.** Pool eligibility behind #2814
   wrkslots-image-reservations; caches inside the bound; evidence pool.
   Tests are that issue's acceptance tests plus: shadow-only pool refuses
   enforcement; allocated blocks below N refuses admission; evidence
   allowance spent refuses artifacts but records the failure.
5. **Enforcement and fence.** New lanes granted or queued or refused;
   memory pool first, disk per substrate; fence keys set pool by pool.
   Tests: old gate and old wrkslots refuse; queue drain before fence;
   rollback leaves grants and storage intact; legacy sum over budget blocks
   new grants by name.
6. **Runtime re-admission and reconciler.** Restart, revive, restore, boot
   id handling, timer, orphan reporting. Tests: reboot voids runtime and
   keeps disk; failed launch holds nothing after expiry; unverifiable lane
   never reaped; restore queues instead of overcommitting.
7. **Reclaim, scratch, and evidence policy.** Ordered reclaim with dry run;
   #2940 scratch-ttl-reservations draws on a pool; failure policy honoured.
   Tests: identical plans from identical state; custody proof required at
   every work-holding rung; target met stops the walk; live and held lanes
   untouchable.
8. **Retire the old checks.** Gate host memory floor for granted work,
   create-time floors for enforced pools, dagrun admission inside grants,
   unlaned reserve shrunk as paths migrate. Tests: each removal shown red
   first on a case the ledger now covers; writers-outside table empty before
   floor protection retires.

## What blocks code now

No shadow slice accompanies this design, because its inputs do not exist
yet and three of its mechanisms are unproven:

- **Sizes.** Profiles, budgets, quotas, and the unlaned reserve need slice 0
  peak measurements. A scheduler tested against invented numbers would prove
  only its own arithmetic, and its record shape would freeze before the
  inventory says what a lane is.
- **Disk probes.** Until #2814 wrkslots-image-reservations M0 passes, nobody
  knows whether the disk pool is a quota image, ext4 per lane, or both, and
  pool identity and eligibility are record-shape decisions.
- **Version fence.** The gate and wrkslots fences are candidates with named
  holes. If the experiments fail, the client protocol and hook placement
  change, which is slice 1 and 2 surface area.
- **Start-path ownership.** Preflight, backstop, revive, and the two
  wrkslots editions need their maintainers' decision with fence results in
  hand; hooks written before it would be speculative integration.

Slice 0 is therefore the next work, and it is measurement and experiments,
not enforcement. The design is ready to be argued with; the numbers in it
that are defaults — 30-minute protection, 4-hour urgent credit, 15-minute
claim and attach deadlines — are stated so shadow data can overrule them.
