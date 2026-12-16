---
title: 'farmd-capped-storage-images: make farmd storage bounds physical by default'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T00:40:00Z
updated_at: 2026-12-16T01:50:00Z
---

# Description

Farmd's storage accounting is ahead of its physical bounds. Governed
`/work` gets a sparse ext4 image at the declared bytes, the bundle
cache evicts to a quota, and the server refuses bulk uploads over its
quota. Checkout, setup, logs, retained attempts, staging, and the
Podman image store still sit on plain filesystems, though, and the
tested image garbage-collection contract isn't wired to any pull or
worker path. A bug or another writer can therefore fill the host
filesystem while every configured number looks reasonable.

This issue sits beside #3065 passive-worker-tiers. That tracker owns
the tiers and their decisions; this one owns making the bounds
physical by default.

# Design

- Server blobs, logs, and staging live on a sparse bulk image sized
  from the bulk quota plus named staging and overhead allowances.
  Job records, workers, tokens, and server identity stay in durable
  plain state.
- Worker attempts and bundles live on a scratch image sized from
  declarations, bundle cache, and explicit checkout, log, and
  overhead reserves. Declared `/work` images nest inside it.
  Credentials stay outside, and unproven custody blocks reaping or
  reformatting.
- A farmd-owned Podman store gets its own proved filesystem and the
  existing LRU collection contract. A shared runtime default store
  is named as a departure, never claimed as bounded.
- The compiler cache stays out of farm version 1. If it's earned
  later, it gets its own image and trigger-inclusive budget.

New installations get images by default. Existing plain trees keep
working through a stated deprecation period, but doctor calls them
accounting-only. A tier that can't prove its mount refuses by name
instead of silently falling back to a plain directory.

# Acceptance Criteria

- ENOSPC stays inside the tier that filled, and doctor distinguishes
  a physical bound from accounting for every tier.
- Admission reserves checkout and log bytes and honours a host disk
  floor before a job runs.
- A live claim and an unproven custody record survive restart and
  migration refusal.
- LRU collection never touches pinned, in-use, or minimum-age
  images, and a cold pull refuses by name when no candidate remains.
- Migration is dry-run first, refuses running jobs and overlapping
  trees, and proves rollback on disposable state before a real
  worker moves.

# Notes

Measure one cold job's checkout, log, peak scratch, and residue
before choosing reserve numbers. A machine due to go away is a
migration source, not a place to provision new storage.

## Nested design and first slice, 2026-12-15

[galaxy_preview_int] The owner asked for everything aside from Podman
images in a nested sparse image if possible, with input, output, and
scratch capped in sub-images the way build targets and a compiler
cache sit in a scratch image elsewhere in this repository. The short
answer is that the bulk and scratch can nest, and "everything" can't
be literal. Where this section and the shape above disagree, this
section is the current reading, including for a dedicated worker
that the earlier note treated as a migration source.

### One outer image per role, and no oversubscription

A server and a worker each get one outer sparse ext4 image, even
where they share a box. One image per host would let one hung or
corrupt FUSE daemon take the queue and the worker together, and it
would tie two backup and upgrade cycles into one file. Inside an
outer image, the sub-image ceilings plus the plain reserves and named
filesystem overhead must fit the outer filesystem. Oversubscribing
sparse ceilings looks free until the outer image fills, and then
ENOSPC lands on whichever tier writes next, which is exactly the
shared-fate problem the sub-images exist to remove. The host can
still fill first, since sparse ceilings may sum past its free bytes,
so the host disk floor from #3065 passive-worker-tiers doesn't go
away.

What stays plain is small, and each piece has a reason:

- Sockets and runtime directories, including the server's Unix socket
  and Podman's runroot. They belong in the runtime directory anyway.
- The transaction lock, any worker or mount-ownership lock, server
  identity, token hashes, and the worker credential. A flock and a
  fsynced directory rename over pinned fuse2fs are unproved here, and
  putting the lock that serializes every transaction inside the
  filesystem it protects buys a few kilobytes at the price of the
  recovery path.
- Custody records and the governor scope record. A successor has to
  reap a dead predecessor's containers before it claims, and it can't
  do that from records inside an image that won't mount. Today those
  records live in the attempt directory, so moving them to a plain
  custody tree is its own slice before any worker image.
- Config, binary, the pinned fuse2fs, systemd journal, and a client's
  collect directory. None of them is farm state.
- The Podman `storage_root`, root and runroot together, for the
  reasons below.

Job and worker records are the one arguable case. They're
count-bounded and small, and a records sub-image is possible once
flock and fsync probes pass. It isn't worth doing first: losing bulk
should refuse uploads, not erase who submitted what, and a records
ENOSPC would stop the server saving a lease or a terminal state.

### Server: input and output caps are a state change first

One content-addressed `blobs/` tree holds inputs and artifacts today,
deduplicated across both roles, and publishing a staged blob is a
rename from `staging/`. A mount can't split that tree, and staging on
a different filesystem from its blobs would break the rename. Separate
caps therefore need a plain-directory state change before any image:
input and output blob trees with a staging directory each, a quota
split the operator chooses, `get-blob` and garbage collection reading
the role from the record, and a migration that copies a blob both
roles reference into both trees. An old binary won't read the new
layout, so downgrade after migration is unsupported and said so.

After that change, the server outer image holds `inputs.img` and
`outputs.img`, each with its staging beside its blobs, plus a
`logs.img` so a log flood can't block artifacts. Staging needs its
own reserve inside each image, because a blob is staged before the
transaction prices it; the connection pools bound that reserve
(two bulk transfers at the 512 MiB blob cap, plus the small pool), so
it's arithmetic rather than a guess. The accounting quotas stay as
the polite refusal before ENOSPC. A first server slice may keep one
bulk image if the owner would rather prove mounts before splitting
the store, but it shouldn't claim input and output caps.

### Worker: two FUSE levels, never three

The worker outer image holds attempt directories and their capped
logs directly, with `bundles.img` beside them and two sub-images per
attempt: the governed `work.ext4` that already exists at exactly the
declared bytes, and a new setup image holding `input.bundle` and the
checkout cloned from it. There's deliberately no intermediate
attempts image, because that would put job I/O through three FUSE
daemons instead of two. The declaration keeps its meaning, since the
checkout doesn't eat `/work`, and a checkout that expands past its
setup image fails its own job by name instead of filling the box.

That needs numbers the config doesn't have. A capped bundle can
expand many times over at clone, so setup bytes per slot are operator
configuration derived from a measured cold job, not a default this
design invents. The outer ceiling also gets its own field rather than
overloading `disk_bytes`, which is advertised to the server for job
declarations; admission and retention then have to reserve setup and
log bytes explicitly, since retention prices retained attempts by
apparent bytes and a sparse setup image would otherwise spend the
budget by its ceiling. Governed workers come first. An ungoverned
worker could get an outer total cap, but its jobs would still share
ENOSPC, and that's not a per-job bound.

The compiler cache and persistent target stay out, as #3065
passive-worker-tiers decided. That design is an accounting pool for
ungoverned profiles, not sub-images, and it doesn't transfer for
free: a target pool image is plausible if the measurement earns a
target at all, while a cache store carries a daemon and its socket
under its own custody unit, so a FUSE store is a separate proof.

### Podman aside doesn't mean LRU is close

Farmd never pulls or prunes, jobs run `--pull=never`, and the tested
`image_gc.rs` contract has no runtime adapter, recorded digests, or
in-use proof. Its filesystem proof is the harder part: a configured
store on the host filesystem shares a device with its parent, so
`CacheFilesystem::verify` refuses it, and a rootless fuse2fs store is
no answer for an overlay graph driver. LRU wiring therefore waits on
a dedicated filesystem a passive worker can actually have, or on a
different proof such as a project quota. Until then the store is an
operator-seeded, operator-collected tier and the audit says so.

### Mounts, recovery, and backup

Farmd owns the mounts and proves each one before it claims or
transacts: pinned fuse2fs by absolute path with no PATH fallback
(the server needs that config too, since only the governor has it
today), `mkfs.ext4` at creation only, a dirty-image policy that runs
a bounded filesystem check or refuses, mode 700 at the root, device
and inode and capacity identity, and the `O_TRUNC` probe on every
mount, because a measured system stack silently kept stale tails.
Nothing falls back to a plain directory. The inner work daemon stays
in the job's storage leaf, while outer, bundle, and setup daemons are
supervisor work, so some job I/O CPU escapes the job cgroup and a
frozen payload doesn't freeze its outer daemon; both get named rather
than discovered.

Three recovery facts shape the wiring. Deleted blocks don't return
to the host today, since nothing trims or discards an attempt image,
so a long-lived bulk image would grow monotonically unless discard
or `fstrim` is proved at both levels. Many filesystem operations have
no bound — a transaction reloads every record, retention walks
attempts, a clone runs to its setup deadline — so a hung outer daemon
needs bounded probes and a refusal path, not threads parked forever.
And backup is a drained, unmounted copy of the images together with
the plain records, or a file-level copy inside them; copying a
mounted image file isn't a consistent state, whatever its size says.

### Probes before any config field

Disposable state and the pinned fuse2fs have to answer these before
the shape above becomes configuration. Each one can stop the design.

1. Nested creation and use: `mkfs.ext4` on a file inside an outer
   mount, then `O_TRUNC`, fsync, rename, flock, hardlinks, mmap, and a
   real git clone at both levels, plus inode exhaustion.
2. A container binding `/work` and a read-only checkout through the
   outer mount, including whether the outer mount also needs
   `allow_other` for the runtime's user-namespace root.
3. ENOSPC in the inner image, the outer image, and the host, each
   landing where the design says and nowhere else.
4. Killing inner and outer daemons mid-job and mid-transaction, a
   worker and server crash, stale mounts after reboot, and filesystem
   check on each dirty image.
5. Discard or `fstrim` returning allocated bytes at both levels.
6. Cost: one small reproducible job and one metadata-heavy build,
   plain against one FUSE level against two, with daemon CPU counted
   beside the job's.
7. Governor shed and freeze, timeout, cancellation, and collection
   over nested mounts.

### Order, and the dedicated worker

The audit slice is built. Next are the probes on disposable state,
then plain custody records and a general mount manager out of today's
attempt-only `DiskImage`, then a governed worker with fresh state,
then the server store split as plain directories, and only then
server images. Podman LRU and any compiler cache keep their own
gates.

A freshly enrolled dedicated worker is the easiest real candidate,
not the hardest: it holds no server state, its attempts are
disposable, the bundle cache is off in the audited fleet, and its
seeded image store stays aside untouched. It should still move
drained and vetoed, after the disposable probes and before bulk work
seeds more profiles and attempts onto it, with the plain tree kept
until one real job and one restart pass. Servers move last.

### First slice built, 2026-12-15

Farmd 0.14.0 adds `farmd storage audit` and nothing else. It walks
each named tier under an entry cap, prints apparent beside allocated
bytes, splits server blobs by role, breaks attempts into their
components, and says whether each bound is physical, accounting, or
absent. It mounts, creates, locks, and contacts nothing, which
governed doctor can't promise, and it never reads token, identity,
or credential content. It was authored while a validation gate was
running on the box, so no cargo ran for it, and the cold review found
what that costs: the slice didn't compile, and behind that error the
caps bounded visits rather than work.

### Review fold, 2026-12-16

[galaxy_preview_int] The audit now follows a named tier root that's a
symlink and says so on its line — attempts on a separate scratch tree
is a supported layout, and pricing the link called it nearly empty —
while nothing nested is followed. One budget charges enumeration and
visits together, attempts sharing it across the root listing, every
attempt listing, and the walks; job records stop at 1 MiB each and
64 MiB in total, read through the cap rather than after a stat, and
the `other` line escapes and clips names before counting the rest.
What couldn't be read stays visible: an unlistable attempt is
custody-unknown, the blob split carries its own missing or unreadable
side, and readable records pass the loader's job checks, duplicates
and misfiling included. `--state` covers the reference server only.
An HTCondor coordinator's `records/`, `cas/`, and `spool/` stay
unpriced and are named as markers, so that state belongs to a later
slice rather than looking like a total here; the nested design above
doesn't cover it either yet.

Focused proof: the 12 doctor-storage unit tests, all 3 doctor-storage
binary tests, the 10 scheduler-quarantine tests that pin the verb
list, and farmd clippy over every target with warnings denied. No full
`make validate`, no live farm, and no coordinator was touched.
