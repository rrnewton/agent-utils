---
title: 'passive-worker-tiers: storage tiers, explicit devices, and build scratch for a passive farm worker'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-14T21:46:08+00:00
updated_at: 2026-12-14T21:46:08+00:00
---

# Description

Tracker for what a passive farm worker needs under it before anyone
claims a standing deployment or a build speedup: one storage identity
per tier, device access granted explicitly rather than by a privileged
flag, and build scratch that is budgeted instead of whatever a cold
clone and a compiler happen to leave behind. Parent context is #3008
job-farm-prototype. Nothing here is implemented, and no slice
below is authorised by this issue alone: each has its own go/no-go, and
the owner decisions at the end come first.

## Terms

- **Passive worker**: a machine that only pulls and runs farm jobs. No
  interactive agents or lanes, no inbound scheduling authority, a
  governed and capped envelope, and a named operator and watcher. It
  is a role a machine is put in, not a kind of machine.
- **Tier**: one storage location with one owner, one byte budget, one
  retention rule, and one answer to "what may be deleted, by whom".
  Two directories on one filesystem with different rules are two
  tiers; one cache reachable under two identities is a defect, not a
  tier.
- **Store identity**: the resolved store a build actually wrote to —
  cache directory, config, runtime directory, and daemon — as opposed
  to the store its configuration intended. A wrapper exported without
  its cache directory silently writes to a default store.
- **Build scratch**: everything a job's build writes that is neither
  input nor declared output: the checkout, the build target
  directory, compiler temporaries, and package caches. Disposable by
  definition; a job that needs it kept declares an output or an input.
- **Explicit device grant**: a worker-administered profile naming the
  exact devices, capabilities, and syscall policy a container gets,
  default empty. The opposite of a privileged flag, which grants a
  set nobody enumerated.
- **Cold / warm**: cold means no usable checkout, image, or compiler
  cache for this commit on this box; warm names which of those was
  present. An unqualified timing is neither.

# Design

## 1. Storage tiers: fix identity before sizing anything

Measured on one development host, 2026-12-14: two compiler-cache
(kache) stores and two daemons, about 207 GiB registered between them
under two nominal 100 GiB budgets. The shared store was the intended
one; the second was the per-user default store, still receiving
entries from shells that carried `RUSTC_WRAPPER=kache` with no
`KACHE_CACHE_DIR`. Neither store was stuck: the automatic eviction
trigger sits above the nominal budget (inferred 110%, evicting to
about 90%; no sweep ever fired between the budget and 1.102x it), so
a budget is not a cap and headroom arithmetic that treats it as one
is wrong by a tenth per store. The shared daemon's environment and
its config file also disagreed about the budget, with the environment
observed to win for the daemon and the client-side rule unisolated.

So, in order:

- One store per filesystem, one daemon, owned by a persistent unit or
  by nothing — never a transient unit plus a self-spawned orphan.
  Every entry point that exports a compiler wrapper exports the whole
  store identity with it or exports no wrapper; wrkslots slot builds
  already go uncached rather than fall back to the silent default
  store (no wrapper exported at all), and shells, farm jobs, and
  ad-hoc builds owe the same rule.
- Retire a duplicate store only after identifying its writers.
  Deleting the store a stale environment still writes to recreates it
  on the next build; the writer is the defect.
- Tiers, each with a byte budget that includes its eviction trigger,
  not its nominal budget: a shared tier for the compiler cache and
  slot target directories on one filesystem, so reflinks and dedup
  are possible at all; a home/state tier for source and durable state,
  carrying no second cache; and a disposable scratch tier,
  byte-budgeted and retention-bounded, that a reaper may empty
  without asking.
- Budget, config file, environment, and documentation name the same
  number, and a doctor-style probe reports the resolved store
  identity a build would use, so drift is a named finding rather than
  a disk-full surprise.

Cross-project sharing is verified weak, which bounds what the shared
tier may promise: with path normalisation off, cache keys are
path-sensitive — a new target directory measured 1 hit in 78, an
exact-path clean rebuild 78 in 78, and 48 hours of ordinary traffic
1 hit in 27. One store deduplicates slots; it does not follow that
another project, or a farm container at another path, hits anything.
Test normalisation on one pair of projects before any farm
integration, and keep the compiler cache out of farm version 1 until
that measurement exists.

## 2. Explicit devices, never a privileged flag

Some validation workloads need a device — `/dev/kvm` is the named
example — or a named capability inside the job container. farmd
profiles have no device, capability, or privileged field today, and
the answer is not to add a container runtime's privileged flag: it
grants every device and capability the runtime chooses, unenumerated
in the profile an operator reviewed, and it cannot be narrowed later
without breaking whatever came to depend on the surplus.

- An explicit device grant in the worker-administered profile,
  default off and empty: exact device paths, named capabilities
  only, a named syscall policy. A job names a profile, as today; it
  never requests a device.
- Rootless first. Whether the needed device is usable from a rootless
  container at all is the go/no-go probe, run before any config shape
  is settled. The fallback is a governed host profile, which loses
  the pinned rootfs — an owner security decision either way, stated
  as one.
- The capability a worker advertises is generated by a probe that
  opened the device, not typed beside it. A typed label beside an
  absent device schedules work to a box that can only refuse it.
- Refused for untrusted work and for any backend where the grant has
  not been proven end to end, by name, with no host fallback — the
  same refusal shape as a broken runtime or an absent pinned image.
- A missing device, a denied open, and a profile that never granted
  it are three different named outcomes, so an operator can tell a
  misconfigured box from a job that wanted more than its profile.

## 3. Build scratch on the worker

A farm job today pays a cold clone and a cold build per attempt: the
opt-in bundle cache can keep the bundle, but it does not remove the
clone, and nothing keeps a target directory. Before designing a warm
path, measure the one that exists — bundle bytes against the input
cap, whether a bundle alone satisfies a consumer's own submodule or
pin checks, cold clone and build time, and scratch bytes at peak, for
one coarse job rather than a scheduler's worth of cells. A
prebuilt-image-per-commit or artifact-as-input shape may be what the
measurement asks for; that is a finding, not a failure.

Whatever shape wins:

- Scratch lives in the disposable tier under a byte budget and a
  retention bound sized from the measured peak, with the disk floor
  enforced before admission rather than discovered mid-build. A job
  refused for scratch is refused by name before it runs.
- One scratch directory per attempt, owned by that attempt, removed
  by a reaper that can prove ownership; a shared warm target, if one
  ever exists, is keyed by everything that changes its contents
  (commit, toolchain, profile, target path) and is never written by
  two attempts at once.
- Timings are labelled cold or warm with what was warm, demo intervals
  are labelled demo, and no speedup is claimed from a single box or a
  single run.
- Residue after success, failure, timeout, cancellation, and worker
  loss is zero or named and bounded — measured, as the existing
  stress evidence measures it, not assumed.

## 4. Order and preconditions

1. Authority and status of the candidate machine confirmed by its
   owner, and anything unlanded on it salvaged before it is touched.
   A machine due to go away is a migration source, not a worker.
2. Storage identity fixed and tiers budgeted (section 1). Every later
   number is measured against a disk that is not quietly filling.
3. The passive worker stood up as its runbook is written — strict
   host keys, a dedicated restricted credential, units and linger
   decided, a pre-seeded digest-pinned image, a health poll and a
   named watcher — and accepted only on tunnel loss and rejoin, mixed
   placement, and zero residue.
4. One coarse consumer validation slice, measured cold first
   (section 3), at a quick level before a full one.
5. The device probe (section 2) as its own go/no-go, only if a named
   workload needs it.
6. Compiler-cache integration last, if the normalisation measurement
   earns it.

Out of scope: build systems whose rules exist only inside another
organisation's tree. The farm runs the portable path a project
publishes, and no claim here implies coverage of a private one.

# Acceptance Criteria

- A probe names the resolved store identity for a slot build and a
  shell build, and they agree or the disagreement is a named finding;
  a farm job names no store at all while the compiler cache stays out
  of farm version 1, and joins the probe only if that changes. No
  entry point exports a compiler wrapper without its cache directory.
- Exactly one compiler-cache store and daemon per filesystem on the
  worker, its budget, trigger, config, and documentation in
  agreement, and each tier's budget and retention written where its
  reaper reads them.
- No privileged flag anywhere in farmd. If a device grant lands: a
  profile without it cannot open the device, a profile with it opens
  exactly that device and no other, the advertised capability comes
  from the probe, and each refusal is named.
- One measured cold job with bundle bytes, clone and build time,
  peak scratch bytes, and residue recorded, and scratch admission
  refusing by name under a budget derived from it.
- Every timing in the closing record labelled cold or warm, with the
  box count and intervals it was measured at.

# Notes

## Decisions needed

Owner: candidate machine status, envelope, and any decommission date;
restricted credential and host-key provisioning and linger permission;
the device security call in section 2; consumer input shape and
validation level; the cache normalisation experiment and duplicate-
store retirement; operator and watcher names. None of these is decided
by filing this issue, and no other machine was touched for it.
