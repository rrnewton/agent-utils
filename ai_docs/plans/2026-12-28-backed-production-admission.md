# #3485 backed-production-admission: plan and first slice

[galaxy-preview, 2026-12-28] Overcommit doesn't have to announce itself as
ENOSPC, but the fix only works if we're honest about which pools are actually
backed. This plan wires summed reservations into slot create and gate launch
on top of #2814 wrkslots-image-reservations' substrate, and it declines to
call a pool backed when the filesystem can't prove the bytes exist. The first
slice below is in code; the remainders are named rather than implied.

## What the code did before

Create checked free space against advisory, provisioning, and emergency
floors. Free now says nothing about ceilings already sold, so twelve admitted
slots could fill a host together, and a sparse slot image bounds one lane
while backing nothing. The gate had no disk term at all: counting slots, an
exclusive class, blackouts, a memory floor, deferral, and a ledger, with the
disk discipline left to arithmetic a person re-anchored by hand. The
reservation image had fully allocated storage, simple quotas, sidecars, sysfs
sums, one flock, and tests, but no caller outside those tests.

## Backing, defined per pool

A reservation is backed when the bytes it sells already exist on the host in a
filesystem whose total size is the budget, proved at admission time rather
than asserted in configuration. That definition sorts pools into two classes,
and the classes never blur in a status line or a refusal.

**Backed pools** are bounded images. The file is fully allocated before
formatting, extent attestation covers `[0, N)`, the mount is `nodiscard`,
quotas are simple and level-0, and admission also refuses unless allocated
blocks still cover N. A host-full write then fails inside one lane's quota or
on a full image, while neighbours and the host keep working. Chunked
`fallocate` under a sparse device doesn't qualify, because a byte count isn't
a position and guest frees punch below any admitted sum.

**Ledger-only pools** are everything not yet converted: sparse slot images,
scratch, validate temp roots, gate logs and evidence, and shared caches that
still live as directories. Admission caps their summed ledger against an
owner budget and still checks the live free-space floor, because a ledger
can't see writers outside it. Status and refusals call these pools
ledger-only, never backed, and each one carries a drain date. An expired
drain date is a named gap in status.

One pool, one ledger, one owner. The ledger lives with the pool rather than
with whichever registry asked first, so two registries sharing a cache can't
each sell the same unspent bytes. A pool names exactly one control directory,
and other registries and the gate are clients of that ledger. Remote placement
is an attribute of a lane, not a global pool: bytes still spend on a concrete
node-local pool, and every reservation carries its `pool_id` and incarnation
so a remote adapter can reuse these refusal names with placement as extra
fields. No adapter consumes that yet.

Holder-clean build output gets no protection at all. It's always reclaimable
without an owner ask, so admission shows such rows as reclaimable, doesn't
count them as committed, and reconcile frees them at any time. The live floor
still sees the physical bytes until something deletes them, which keeps the
ledger honest; least-recently-used reclamation is later work, not this slice.

## The owner's numbers, in one file

The pool file follows the memory floor's precedent, since that one already
works across teams: a single host file, `~/.local/etc/host-limits/disk-pools.toml`
(override `$DISK_POOLS_CONFIG`), with the reader and contract in the
repository. It names each pool's kind, control directory, budget, metadata
reserve, unallocated floor, contingency, default lane and validate bytes,
ceiling, lease, gate classes, and drain dates. Required numbers have no code
defaults, so a configured pool with a missing number refuses by name, and an
absent file means admission isn't enabled rather than enabled with invented
lines. The tool reports the file's path and digest in every refusal and ledger
row, so a number's provenance isn't anyone's memory.

## The ledger

Sidecars v2 extend `wrkslots-reservation/v1` instead of replacing it, because
the substrate's arithmetic is already the hard part. A v2 row adds `pool_id`,
an exact-key `owner` record (kind, stable identity, registry, agent, slot, run
id — the same record exported outputs read for provenance), a `lease` with an
expiry and renewal rule, a one-line `purpose`, the `backing` class judged at
admission, the pool file it was judged against, its allocation path,
grandfathering where it applies, whether a disk-floor override was recorded,
and whether it's reclaimable build output. An older reader refuses v2 by
schema rather than half-reading it, so the build deploys before any pool
enables v2.

One flock per pool serialises reserve, commit, raise, release, and reconcile,
held for evidence, arithmetic, and sidecar writes, never through a checkout, a
hook, a kill, or a gate's wait. Inside wrkslots the pool lock is a short leaf
lock under the mutation locks, which reverses the substrate note's order;
nothing holding a pool lock may call back into wrkslots, and the lock-order
checker ranks it. The gate takes its own admission lock first, so the two
domains nest in one direction only. A bundle spanning pools takes locks one at
a time in canonical pool-id order and never holds two at once.

The sum counts the metadata reserve, unallocated floor, and contingency before
anyone, then sidecars at face value as a floor (more when a qgroup already
references or allows more), the top-level tree and unnamed qgroups on backed
pools, and grandfathered rows on ledger-only ones. Any uncapped, unexpected,
unreadable, or inconsistent evidence pauses admission by name. Doubt counts
and pauses; it never reads as zero.

Reserve writes the sidecar durably before the allocation may exist, and
retrying the same operation id returns the existing row rather than selling
the bytes twice. The retry renews the row's lease under the pool lock, since
a creator demonstrably retrying is evidence of work; without that, a
stranded row whose lease had run out would stay expired into its journal,
and a reconcile whose journal scan ran before that journal existed could
free a journaled create's row underneath recovery. Commit requires proof: a subvolume, its id, and a level-0
limit equal to the bytes on a backed pool, or an allocation that stands there
on a ledger-only one. A gate run is the one pathless case, since its bytes
land across a temp root, logs, and caches, so its row commits on the run
itself and other kinds without a path stay asks. Release waits for the filesystem where a filesystem can
answer, and pending bytes stay counted and named as pending return. Expiry is
deliberately not deletion: a lease that runs out becomes an ask with a named
owner while its bytes keep counting, and can't-tell evidence renews nothing
and deletes nothing.

## The doors in the first slice

**Slot create** charges its covering pool just before each journal write, Eden
and Git alike, under the journal's own operation id, and the journal names the
reservation back through its extension slot on every rewrite. Commit lands
between the active write and the journal clear. Eden's proven inline rollback
releases what it just cleaned, while a Git failure deliberately leaves the
journal, the partial slot, and the counted bytes for recovery. The charge
prices the bound the slot actually gets — image plus state ceilings, or the
worktrees-image quota — while a plain worktree has no bound, so it pays the
default and the ledger can't stop its writer. Removal through a finish
journal releases an exact row once the slot is proven gone, and it only ever
warns, because cleanup must stay ungated by free space even under a malformed
pool file. A backed slot pool refuses `reservation-lane-lifecycle-missing`, since
no lane can be created in a reservation image yet and pretending otherwise
would be the whole bug in a new place.

**Gate launch** admits at grant time rather than at enqueue, because a queued
ticket holding bytes idle is how a queue turns into a deadlock with good
manners. Enqueue declares the need from the pool's class table — a launcher
may state a larger need, never a smaller one than its class floor — and
refuses what can never fit. The grant reserves inside the gate's admission
lock, so a ticket behind the head can't slip between a decision and its
reserve, and it protects the bytes same-tier tickets ahead need, which covers
a head parked in its memory wait as well as one already disk-waiting. A gate
that doesn't fit waits visibly as `disk_waiting` on the ticket, in history,
and in the ledger, and that time doesn't count against `--wait-timeout`. A
genuine nested phase reserves nothing again, since its parent holds the bytes
and is blocked on the child. The declaration is resolved again immediately
before the enqueue, so a pool landing during a long preflight still judges
the gate, though one appearing after the enqueue can't reach a queued ticket.
The ticket freezes the ledger's home, because a moved `control_dir` would
otherwise let queued gates reserve against an empty ledger while running ones
release into the old.

**`wrkslots disk-pools`** is the verb other registries client through: status,
reconcile (dry run by default), reserve, commit, release, and grandfather,
with no project needed anywhere. Status answers without root and without a
lock, degrading by name where evidence is missing.

## Refusals, recovery, and migration

A refusal names the pool and its class, the arithmetic with every encumbrance
class, the largest admissible request, the holders in plain words, the pool
file's path and digest, and the remedy that actually applies. Ledger-only
pools say so where the pool is named, and pause-by-doubt refusals name the
missing evidence rather than reporting a budget problem they haven't proved.
Malformed files and missing lifecycles carry no arithmetic, since there's no
sum to show. There's no override past proven backing or
past a summed budget; `--override-disk-floor` bypasses only a ledger-only
pool's live free floor, records itself in the sidecar, and shows up in status.

Reconcile judges stranded state from evidence rather than age alone, dry run
by default and idempotent on apply. It scans the project roots the pool file
names for create journals before it judges anything, and an unreadable root
pauses it by name. An expired `reserved` row no journal knows and with no
allocation goes free, holder-clean build-output rows go at any time without
an ask, and pending-delete or live ledger-only rows go once their allocation
is provably absent. An unrecorded path isn't an absent one, so pathless rows
outside the gate stay asks, and ledger doubts stand in the report beside the
rows. A live backed row whose subvolume vanished
counts and pauses until teardown is recorded, and unnamed bytes are never
auto-deleted. A killed creator is the case to keep in front of the
implementation: its bytes stay counted from the sidecar write onward, its
retry resumes rather than double-sells, and its abandonment becomes visible
at lease expiry with a named way back.

Existing slots don't get pretend reservations at their ceilings, because that
arithmetic is obviously false on a host whose ceilings oversell its free space
several times over, and counting it would pause admission forever while
teaching everyone to reach for an override. Instead, the verb records one
grandfathered ledger-only row at a time from measured allocated bytes the
caller supplies plus the headroom the owner sets — there's no inventory tool
yet — each row naming its measurement and drain date, recorded even
when the pool is already over budget so new admission refuses honestly.
Grandfathered rows only shrink: growth refuses by name with the migration
route, while cleanup, rescue, and removal never need headroom they don't have.

## What the first slice doesn't do

- **Backed pools have no production door yet.** The pool file carries no image
  or mount settings, so nobody gathers qgroup evidence outside fixtures, the
  `disk-pools` verb refuses backed sales as
  `reservation-backed-evidence-unavailable`, and #2814
  wrkslots-image-reservations' lane lifecycle still has to land first. The
  backed ledger is real and fixture-proven; it isn't reachable from a door.
- **Recovery resume and abort don't move rows.** A resumed create leaves its
  row `reserved` and counted, and an aborted create leaves a row with no
  allocation until expiry lets reconcile free it. The journal names the
  reservation either way, so the follow-up's small.
- **The smaller doors still stand open.** Register and import publish
  allocations that already stand, recycle keeps a charged slot's row but lets
  its owner and lease go stale, and a missing cache root at run time or an
  image ceiling raise admits nothing. Removal routes without a finish journal
  rely on reconcile, and cache rows a slot holds aren't released by removal.
- **Only a retry renews a lease.** Resuming a row under its own operation
  renews it under the pool lock, since the retry is itself evidence of work
  and an expired row mustn't ride into a journal. The core also accepts
  transcript progress, a gate ticket, or CPU movement, but no probe supplies
  that evidence and no door calls it yet, so long lanes will still become
  expiry asks. A killed gate
  likewise strands a live row as an ask until ticket-gone recovery exists.
- **One pool per gate.** There's no bundle across temp, logs, and cache at the
  gate door (the core has bundles), no headroom check inside the slot's own
  reservation, no measured-peak narrowing of class needs, and no end-of-run
  referenced bytes. Older gate clients ignore the new ticket fields entirely,
  so enabling a pool file is an operator rollout after older waiters drain.
- **The other edition refuses writers host-wide, and says nothing in status.**
  A standing pool file, malformed included, refuses its writers by name,
  because it doesn't parse the file and can't tell which project a pool
  covers. That's deliberately blunt, readers keep working, and its status
  still doesn't describe pools. The crate compiles with clippy clean on
  its own targets; its tests and the cross differentials belong to the
  gate, so no Rust test result stands behind this slice yet.
- **Fuzz invariants aren't in the shared harness.** Admission needs a pool
  fixture the lifecycle harness doesn't build, so the invariants — the sum
  never exceeds backing, no operation sells twice, recovery is idempotent —
  live in focused tests until that fixture exists. Least-recently-used
  reclamation of holder-clean build output is later work too; this slice only
  stops protecting it.

## Proof

Fixtures and throwaway directories only, with clocks and free space injected
and waits on conditions. The core tests plant an overcommit and watch admission
refuse it by name with its holders, kill a creator with SIGKILL and keep its
bytes counted until recovery frees them, race two creators for the last bytes,
refuse a second registry through the same ledger, roll a bundle back across
two pools, rehearse migration from grandfathered rows to an empty pool, and
pause backed admission on unnamed, nested, uncapped, and underallocated
evidence. The gate tests refuse a never-admissible need at enqueue, show a
visible disk wait that makes progress after a release, and pin no-leapfrogging
with two slots so plain FIFO can't pass them for the wrong reason. The create
tests charge a real temp-project create, refuse a full pool naming its holder,
and keep inert ticket and journal shapes as they were. History and ledger
rows gain null disk fields either way, and gate status gains one line saying
whether admission's on.

Nothing live was enabled by this slice. The owner still owes the pool file's
numbers and any image creation, which spends real host disk at once and never
runs from a lane.
