# farmd checkout-plus-target lease

[galaxy_preview_int] 2026-12-16. This plan governs the lease core in
`rs/farmd/src/checkout_target_lease.rs` and the wiring that still has to
put a job on it. It sits beside the hash-addressed manifest plan, whose
run modes and cache receipt it implements the target half of, and it
draws its custody rules from the #3114 distributed-dag-partitioning
cache custody slice. The numbers come from #410
farm-ci-local-cross-host lane 2, a pre-registered measurement of 14 real
commits plus two reruns at workspace scale on one box, with the harness
and 101 cell records kept in scratch beside that lane's report.

## What the measurement settled

Kache alone ran the realistic mix at 99.2% of plain wall time, because
on most jobs it recompiled a test binary whose exact key its store
already held. A persistent target under a fresh clone managed about
97%, for a plainer reason: the clone makes every source newer than the
target, so cargo called 346 of 463 artifacts dirty on every job. The
shape that worked kept the checkout's mtimes beside the target, where
cargo's own freshness bookkeeping does the work and kache contributed
zero hits. That ran the real commits in 50.3% of plain wall time and
half the CPU, or 58.6% per commit reweighted by the last 500 commits.
Reuse in place was also the cheapest setup measured, half a second
against 4.8 s for clone plus checkout plus verify, because the git
index stays valid and the delta is only the files the commit changed.

Two floors bound the gain and neither belongs to this design. Thirteen
crates embed HEAD through their build scripts, so a commit touching no
Rust still costs about 83 s of rebuilding them and their dependents, and
commits to the largest crate cost about what plain costs because the
changed crate is the critical path. Selection and a smaller provenance stamp are worth
more than anything else here. The lease is still worth building, since
half the build wall time on most commits isn't small, but nobody should
sell it as fixing those floors.

## The pair is the unit

A lease covers a checkout and its target together, under one exclusive
lock, and no API hands out either half alone. The receipt enforces the
same rule from the other end: a retained target under a cold clone
refuses credit, because that's the measured 97% shape wearing a warm
label. A cold pair therefore starts with an empty target beside its
clone, and a pair whose target was discarded over its ceiling keeps its
checkout and starts the next target empty.

Identity is derived, never asserted. `PairIdentity` fingerprints the
profile manifest, which already carries the image digest, argv,
environment, sandbox recipe, target mount and ceiling, and the kache
store where there is one. Submitter credential and repository ride
beside the fingerprint for custody rather than correctness, since a
target holds artifacts built from source and the checkout's `.git`
accumulates bundles. A toolchain change is a different pair, and so is
another submitter's identical profile.

Container mounts make the pair portable between slots. Cargo
fingerprints carry absolute paths, so every pair has to appear at the
same `/checkout` and the same cache mount, whatever host directory
holds it. Host profiles get no pair at all, which the manifest already
implies by giving them no fingerprint.

## Materialising a checkout without losing the mtimes

> Never `checkout -f` after a reflink. The reflink changes every inode,
> git's index trusts nothing, and `-f` rewrites the whole tree. Lane 2
> made that mistake in its first stream, and the result looked exactly
> like a cache that doesn't work.

The core doesn't pass `-f` anywhere and doesn't run `git clean` either.
Without `-f`, git rehashes the stat-dirty files, finds them clean, and
touches only what the commit changed — 14 of 20,063 files in the
measured transition, where the forced version touched all of them. A
retained checkout's delta is a fetch of the bundle's commit and refs, a
check that the commit's tree is the tree the job declared, a plain
`checkout --detach`, and a verification at the exact HEAD and tree with
ignored files counted as dirt. The ignored clause matters here in a way
it doesn't for a fresh clone, because `.gitignore` is submitter content
and a retained tree has had chances to accumulate what it hides.

Order carries the custody. The journal is judged against the current
tree before anything moves, so an idle record over a dirty checkout
quarantines the pair instead of letting the delta hide the dirt. A
bundle that doesn't hold the commit, or holds it under another tree, is
the job's input being wrong, and those refusals leave the pair idle
exactly as it stood. The journal goes to `leased` on disk before the
tree moves, which is what stops the next job trusting a half-moved
checkout after a crash. A rerun of the commit a pair already holds
checks out nothing, and fetches nothing either where the bundle's refs
are the ones already standing.

### What `.git` names, and what it merely holds

Every lease canonicalises the checkout's refs to its own bundle, cold
pairs included, because the manifest keys a bundle by its bytes
precisely on the grounds that refs and history are observable. Without
that, a reused checkout would still name whichever bundle cloned the
pair first, and a validation-shaped job reading a base ref would get an
answer from the pool's history. A cold pair is therefore initialised and
fetched rather than cloned — a clone brings an origin pointing at a host
path, a local branch git picked by guessing, and remote refs, which is
no shape to canonicalise a reused pair to.

What a job may rely on is then small enough to say. HEAD is detached at
the declared commit, and `refs/heads/*` and `refs/tags/*` are exactly
what this job's bundle advertises, proved before the pair goes out. No
origin, `FETCH_HEAD`, reflog, notes, replace refs, or remote
configuration survives a lease, and a HEAD-only bundle — the farm's
ordinary shape — leases with no refs at all. The object store is the
boundary, and it's a real one: unreachable objects from earlier bundles
of the same submitter and repository stay where they are, since pruning
per lease would spend the saving the pair exists for. A job that goes
looking for objects its refs don't reach is reading the pool, not its
input, and neither their presence nor their absence is promised.

The target gets judged on the same terms as the checkout. Release
records a fingerprint of every entry's path, kind, mode, mtime, size,
and symlink destination, and the next lease measures the tree again
before it calls the target anything. An operator who emptied a target
between attempts costs the pair its warmth loudly, through quarantine,
rather than earning a warm receipt for a cold build; something
repopulating a discarded target doesn't arrive as a free retained one
either. Reading the bytes would tell more, and hashing a multi-gigabyte
target per lease would also spend the saving, so a file rewritten in
place with its size and mtime restored stays invisible. That's the
stated limit, not an oversight.

## Concurrency is a reserve pool

A leased pair's checkout mounts read-only, but its target is being
written, so there's no honest way to snapshot the pair mid-job. A
filesystem snapshot of a live target would be crash-consistent at best,
and cargo fingerprints from no single moment aren't something to hand
the next job. `snapshot_reserve` therefore reflinks an idle pair into a
free slot while holding both locks, and wiring calls it between attempts
to top the pool up to the configured width. The donor can't be leased
for those seconds, which is the price said out loud rather than a race
hidden in the copy.

The reflink preserves mtimes, modes, symlink targets, and hardlinks
inside each tree. Hardlinks between checkout and target deliberately
don't survive, since a shared inode would let the writable mount rewrite
the read-only one. A filesystem without `FICLONE` refuses by name
instead of copying, because admission priced a reserve as shared blocks
and a silent copy spends disk nobody accounted for. Extended attributes
aren't carried, and target files an identity-mapped job left owned by a
subordinate uid may not even be readable by the worker, so identity
profiles owe a live proof before they get pairs.

Selection prefers the idle pair already at the job's commit, then the
most recently released, then a cold pair in a free slot. Commit distance
isn't judged beyond that, since knowing which checkout is closest would
mean fetching the bundle into each one to ask. Every slot locked is
`lease-unavailable`, which the receipt already names as a plain-fallback
reason, so a busy pool costs a job its warmth rather than its run.

## Crashes, ceilings, and what quarantine means

Releasing a pair is an explicit call the caller makes once it has proved
the container gone. Dropping a lease, or dying with one, leaves the
journal leased, and the next acquire quarantines that pair and reuses
its slot cold. Half an attempt's target isn't worth the correctness
question, and the checkout may be half-moved besides. Dirty and corrupt
slots go the same way, with the note riding the lease that recovered, so
broken custody in one slot neither fails a job another slot can serve
nor disappears silently.

A setup timeout isn't broken custody, and every proof that moves an
idle pair judges it in one place so none of them can drift back. Bounds exist
because hosts run hot, so a tight one that a loaded `git status`
misses shouldn't park a healthy multi-gigabyte pair in quarantine;
repeated tight attempts would drain the pool one unbroken pair at a
time. The caller hears `setup-timeout` instead. The journal carries
the safety in both positions: before the delta it still says `idle`,
so the next attempt re-proves the pair from scratch and can reuse it,
and after the pair goes to `leased` the next acquire quarantines it
through the crash path rather than trusting a checkout a killed delta
may have half-moved. Release gets the same judgement, since a proof
that ran out of bound there isn't dirt either.

Quarantine is a rename, never a deletion. The cache custody slice
learned that lesson twice, once with a stale journal over a recreated
slot and once with a fenced retry that hadn't proved what it deleted, and
this core doesn't need a third. Only staging the process just created
and a target over its ceiling are deleted, both under the slot lock.
Quarantine eviction is an operator's decision the wiring slice has to
bound, since an unbounded quarantine is a disk leak with good manners.

The ceiling is enforced between attempts, as the manifest plan requires,
and it discards the target whole. Cargo targets don't trim safely
artifact by artifact. Measurement counts allocated blocks with hardlinks
once, while reflinked extents still count in full for each pair, which is
conservative and honest about what admission can't know without asking
the filesystem which blocks pairs share. `pairs()` gives admission the
resident roots across every slot, not only the configured width, since
shrinking the width doesn't free a higher slot's disk. A corrupt journal
refuses the inventory rather than pricing the pool without it.

One lock rule came out of the tests rather than the design. A child
forked by another thread holds every descriptor until it execs,
close-on-exec included, so a released pair looked leased for the length
of a git spawn and the next job started cold in another slot. The lock
therefore gets a half-second grace before it counts as busy. A job holds
its pair for minutes, which makes that an easy line to draw. A busy slot
stays busy for the whole scan, the deadline caps each grace and is
checked between slots, so a full pool says `lease-unavailable` inside
the setup bound it was given rather than well past it.

## Credit and provenance

Warm runs count in full for ordinary CI, and the receipt says what the
run assumed. That decision was already settled; this slice makes the
receipt describe a pair rather than a directory. `TargetProvenance` now
carries the repository, how the checkout was materialised, whether the
target started empty or retained, the commit the checkout was proved at,
and the commit it held before. The proved commit has to be the job's own
`/checkout` commit, judged against the job, so a receipt can't ride a
row for a commit the pair never held. A rerun names its own commit as the
previous one, which is how a reader tells a rerun's seconds from a
delta's.

Nothing here claims reproducibility. A cached result still gets no
action-cache entry and no verification quorum, and equality with a plain
run stays a measurement through shadow comparisons. Kache keeps its own
halves of the receipt, but it doesn't get a second hearing as the reason
for this work until someone explains the skipped restores lane 2 found,
ideally with the per-package cell that report asked for. A target-only
profile is the shape to wire first.

## What wiring still owes

1. Worker configuration names the lease root, the repository identity
   for each cached profile, and the pair width. The root belongs on the
   central caching filesystem under the storage rules the doctor already
   judges, and admission counts resident pairs before promising disk.
2. The executor mounts the pair read-only and writable at the profile's
   fixed paths, drops every inherited cargo and cache spelling before
   setting the attempt's environment, and releases the lease only after
   container custody is proved gone. Identity-mapped and governed
   profiles prove themselves live first, including who owns the target
   files afterwards.
3. The attempt and ledger row carry the receipt, with setup phases mapped
   into the typed timings. A lease that's unavailable falls back plain by
   name, while contradictory custody refuses the attempt rather than
   hiding behind a slow build.
4. Housekeeping tops reserves up between attempts, bounds quarantine,
   and evicts whole idle pairs under a root quota. The checkout's `.git`
   grows with every bundle it fetches, so its bytes count beside the
   target's even though the profile ceiling names only the target.
5. Slot and agent imports come last, if at all. The existing custody
   transfer moves one tree under one journal, and a pair needs both trees
   under one proof. A slot target built at host paths also wouldn't match
   the container mounts cargo fingerprinted, so an import only pays where
   the slot built under the same profile.

The live proof wiring should show is the one lane 2's numbers predict: a
real validation-shaped job, a docs-only successor that cargo finds mostly
fresh, a concurrent job on a reflink reserve, and a killed job whose pair
the next attempt quarantines instead of trusting. Until then this is a
tested core with no caller, and the guide shouldn't claim more.
