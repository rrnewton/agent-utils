---
title: 'passive-worker-tiers: storage tiers, explicit devices, and build scratch for a passive farm worker'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-14T21:46:08+00:00
updated_at: 2026-12-15T12:37:14+00:00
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

One name below has moved since this was written. The manifest mode this
issue calls `cached-dev` is now `cached`, because a warm run earns ordinary
CI credit beside its receipt instead of being capped at developer credit,
and the old spelling refuses as an unknown mode. Everything the issue says
about the contract being unwired still holds.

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

## Reconciliation and next slice, 2026-12-15

[spacecraft-preview] Design only, read against farmd 0.10.1; nothing
below is implemented by this note, no machine was probed, and the
original text above is kept as filed. Where they disagree, this
section is the current reading: "nothing here is implemented" and
section 2's "profiles have no device field today" are stale.

### What has landed since filing

- **Devices (#3066 farmd-device-profiles, 0.7.0/0.7.1).** Default-empty
  `executor.devices`, closed allowlist of exactly `/dev/kvm` `rw`,
  ungoverned rootless Podman at `network: "none"` only, non-empty
  `allowed_submitters` required, probe-generated `dev-kvm` (typed
  labels refuse), admission and per-attempt recheck, exact
  `--device=` beside `--cap-drop=ALL`, settled `privileged` emptied,
  and devices/capabilities/seccomp in manifest schema v2 /
  `SANDBOX_VERSION` 2. Host, Docker, oci-runner, egress/host,
  governed, `CONTAINER_HOST`, and HTCondor refuse by name. Recorded
  live on one host (not the `0660 root:kvm` case, no standing worker,
  no guest workload). Section 2's acceptance is met in code for that
  one shape; a device on a given box remains its own owner go/no-go,
  and device cacheability must be settled before any cache wiring.
- **Store identity (#3067 kache-store-identity, first slice).** A
  Python full-doctor kache section with identity, second-daemon,
  default-store, and wrapper-without-store findings, fixture-tested.
  Writer attribution, the GC trigger from source, budget/registered
  bytes, the build-path refusal, the Rust half, and orphan retirement
  remain that issue's, not this one's.
- **Runbook and accounting that already exist.**
  `common/docs/farmd/OPERATIONS.md` carries the passive-worker
  checklist and the honest disk arithmetic; setup timings (cache
  state, bundle bytes, fetch/hash/clone/checkout/verify ms) ride the
  terminal reason; a governed `/work` is an ext4 image of the declared
  bytes; the opt-in bundle cache is quota- and count-bounded; finished
  attempts are pruned to the newest 20 and, governed, inside the disk
  left by running declarations and the whole cache quota.
- **Pure contracts, unwired.** `manifest.rs` `cached-dev` (shared
  kache store plus persistent target, network `none`, dev-only
  credit) and `image_gc.rs` (dedicated filesystem, hysteresis) are
  called by no worker path. Neither is a tier a box can be put in.

### Four axes, not one tier enum

Do not add a machine `tier` field or enum (`devserver` / `desktop` /
`donor` / `untrusted`). The word tier in this issue is a storage
location; the other distinctions already have owners, and they vary
independently — a desktop can be trusted, a devserver governed or
not, an untrusted node either shape. One enum would either duplicate
them or, worse, start granting by tier.

1. **Governor profile and presence** (`governor.rs`, optional;
   absence is ungoverned). `devserver`: 50% CPU/memory floor ramping
   to 90% on proven idle, no-session may count as idle. `desktop`:
   0% floor (payloads frozen, setup/collection uncapped supervisor
   work), no-session is not idle. Unknown presence never means idle
   in either. These are envelope defaults an operator may override
   within bounds; they confer no trust, device, cache, or network.
2. **Trust**, from credential and enrollment, never worker-asserted
   (`Trust` in `quarantine.rs`; OSS_HANDOFF tiers 0–3). Shipped pull
   workers are trusted machines running trusted code; HTCondor
   execute nodes are the untrusted tier (no devices, no bundle or
   compiler cache, checked one-upload outputs); untrusted donors are a
   different, unbuilt system (public work, quorum or a checker).
   "Desktop donor" names nothing shipped: a donated desktop is
   either a trusted governed pull worker or tier 3, and calling it a
   tier must not blur which.
3. **Profile/executor** (worker-administered): host (trusted
   same-UID code, accident boundary), digest-pinned container,
   network, cpuset, and explicit device grants default empty. A job
   names a profile, never a device, store, or command. **No blanket
   privileged, and no device, capability, cache, or network grant by
   governor profile, trust, or storage tier alone** — each is named
   in the profile or refused, default off.
4. **Storage tiers**, below: where bytes live, who owns and deletes
   them. Placement on a tier grants a job nothing.

One collision the axes expose: the checklist's passive worker is
governed and capped, but a device grant today is ungoverned only
(`device-governed-unproven`). A KVM workload therefore cannot be both
governed and device-granted; proving the governed device cgroup or
accepting an ungoverned box is a decision, not a config spelling.

### Storage tiers as shipped, and the gaps

`disk_bytes` is one asserted number, not a detected filesystem and not
the sum of these tiers. Admission compares running declarations with
it and reads no `statvfs`; no disk floor is enforced before admission.

- **Durable state and credentials.** Worker `state_dir` (0700, one
  worker per directory) and credentials under
  `~/.local/state/farmd/credentials/`, local and excluded from sync.
  Owner: the operator. Nothing reaps it; custody never proven removed
  is never pruned. Server state is its own tier on its own box
  (`--max-state-bytes` and friends, OPERATIONS) and is not worker
  scratch however the boxes are co-located.
- **Image store.** Per-profile Podman `storage_root` where set, else
  the runtime's resolved store, which may be shared with non-farm
  work. Unbounded by farmd: it never pulls or prunes, image GC is
  unwired, and removal is a drained operator act against named
  digests. Budget current plus rollback plus next seed. A shared
  default store is two owners on one tier; a passive worker should
  name `storage_root` or record the sharing as a departure.
- **Bundle cache.** `state_dir/bundles/`, opt-in (`bundle_cache_bytes`
  default 0, at most `disk_bytes`), content-hash keyed with no
  submitter in the key, oldest-used eviction, no TTL, never
  advertised. Trusted pull worker only: containers cannot reach it,
  host profiles are same-UID code that can read all of state, and
  HTCondor/donor tiers get none. Admission does not reserve for it,
  so governed bounded bytes worst-case at `disk_bytes +
  bundle_cache_bytes` (full declarations beside a full cache,
  retention then pruned to nothing), not `disk_bytes`.
- **Attempt scratch.** `state_dir/attempts/<job>-g<n>/`: checkout,
  work, log. One directory per attempt, never shared. Hard-bounded
  only where governed, and then only `/work` (ext4 image of the
  declaration); checkout, setup, and log are outside every
  declaration on every shape, ungoverned container and host disk have
  no quota, and ungoverned retention bounds a count of directories of
  any size. Container `/tmp` and friends are bounded tmpfs charged to
  payload memory, not disk. This is section 3's unmeasured tier: no
  peak or final scratch bytes are recorded anywhere.
- **Compiler cache and target.** Absent from farm version 1, below.
  On the box generally it is #3067 kache-store-identity's tier, with
  a budget that includes its eviction trigger; farmd neither knows
  nor bounds it.

Same-filesystem placement is an operator fact farmd does not check:
state, bundles, and attempts are one tree by default (a mount can
still split them), while `storage_root` and any compiler store may
or may not join them.
Reflink/dedup between checkout, target, and store is possible only
where they do, and is a reason to report the layout, not to promise
a speedup.

### Kache and target sharing, if it is ever earned

The issue/design do tie it in, and the answer is already mostly
settled in the unwired `cached-dev` contract — restated here so this
tracker does not re-decide it:

- **No kache in farm v1** (#3067 kache-store-identity acceptance),
  and no wiring until the normalisation/hit measurement in section 1
  earns it. Note the tension to resolve then, not now: the manifest
  pins path normalisation and the build-script cache to `0`, so a
  measurement that only pays with normalisation on is a manifest and
  trust change, not a config flag. Fixed in-container `/checkout` and
  `/cache/...` mounts may make exact-path hits likelier than the
  1-in-78 slot measurement; that is a hypothesis for the measurement,
  not evidence.
- **Shared store, per-worker target — never the reverse, never
  cross-trust.** One kache store per filesystem under its own custody
  unit (farmd never starts, creates, prunes, or repairs it, and
  refuses rather than degrades when unit or store is absent); the
  persistent target derived from worker slot, profile fingerprint,
  and submitter credential, so no two live attempts and no two
  submitters share a root, bounded by `max_bytes` between attempts.
  Trusted submitters only, network `none`, wrapper from the pinned
  image, whole store identity exported or no wrapper, inherited
  `RUSTC_WRAPPER`/`KACHE_*` dropped first. HTCondor, donor, host, and
  hermetic profiles get neither.
- **Credit does not follow the bytes.** Cache contents are undeclared
  mutable inputs: dev-only, no farm cache entry, no verification
  replica, no ledger credit, however many replicas agree. A shared
  store is also a shared poisoning and existence surface among the
  trusted submitters who may use it; per-submitter targets do not
  undo that, and a box whose submitters must not see each other's
  build residue does not enable `cached-dev` at all.
- **The host-profile leak, named.** Container jobs get image
  environment plus thread caps, but a host payload inherits the
  worker's environment — so a unit carrying `RUSTC_WRAPPER=kache`
  without `KACHE_CACHE_DIR` writes farm jobs into the default store
  today, against section 1's "a farm job names no store". Scrubbing,
  refusing, or exporting the whole identity each break a different
  trusted operator's working setup, and #3067
  kache-store-identity already holds the build-path refusal as an
  owner decision on unverifiable identity. Recorded here so the
  passive-worker checklist is not read as covering it; not decided.

### Code slice 1, decision-free: doctor names the tiers

The smallest slice that needs no owner number, new config, wire
change, or admission change: `farmd doctor --config FILE` gains
storage lines for the config it already loads, so the checklist's
"budget each box in writing" starts from resolved facts instead of
prose. Not built here — unrun code beside a design note would still
owe a version, docs, and tests, and the shape below is the contract
for whoever builds and runs it.

Read-only describes only the new storage probe, not doctor as a
whole. The existing governed `ext4-image` doctor already calls
`secure_state_root` before its mount probe (#3079
farmd-doctor-state-permissions): an absent `state_dir` is created
mode 700, an existing wider one is refused by name without being
probed under, and on success the probe writes a minimum image under
the root. Ordering is therefore part of
the contract: compute and print the storage lines after the
existing governor lines and before the profile reports. A governed
`ext4-image` root that doctor just created is thus reported present,
never missing-then-created; if creating or probing it was refused,
the lines report whatever exists then, beside that nonzero verdict.
The storage probe itself creates nothing — no `state_dir`, bundles,
attempts, or `storage_root` — so those tiers stay missing where they
were missing, and running before the profile reports keeps a runtime
probe from changing a `storage_root` before it is named.

- One line per tier the config names: `state_dir`, bundles (quota, or
  off), attempts, and each distinct profile `storage_root`; a
  container profile without one says its image store is the runtime's
  resolved store (already in that profile's doctor report), shared
  and unbounded by farmd. No kache line: farmd has no store in v1, and
  inventing a probe here duplicates #3067 kache-store-identity.
- Per line: path as configured, present or missing (missing is named,
  never created by the storage probe, and its filesystem read from
  the nearest existing ancestor, said as such), filesystem identity
  (`st_dev`) so same/different filesystem is read off the report, and `statvfs`
  capacity and available bytes. Reuse `image_gc.rs`'s usage reading
  rather than a second `statvfs` wrapper; its GC policy stays unwired.
- The arithmetic, stated once: governed bounded worst case
  `disk_bytes + bundle_cache_bytes` plus running checkout/setup/log
  and the image store outside it; ungoverned, "no hard disk quota:
  declarations are accounting, retention is 20 directories of any
  size". Available bytes under the bounded worst case is a named
  finding on the line, not a doctor failure — the filesystem may be
  shared, the cache empty, or the operator's budget deliberately
  larger than today's free space, and doctor cannot tell. Nothing
  walks attempts or bundles: present-bytes accounting on an unbounded
  tree is its own bounded-walk design, and `attempt_bytes` already
  shows the apparent-vs-sparse trap.
- No environment line. Doctor's own environment is not the unit's,
  so naming `RUSTC_WRAPPER` here would certify the wrong process;
  the host-profile leak above belongs in the worker or its unit
  template, under the owner decision.
- Tests, fixture-only: governed config with cache on (worst case is
  the sum), cache off, ungoverned wording, shared vs distinct
  `storage_root`, profile without one. A missing `state_dir` is
  tested only where doctor creates nothing — ungoverned, and governed
  with `disk_quota: "none"` — named missing in both and still absent
  afterwards; the governed `ext4-image` case instead pins the
  ordering above (an absent pinned `fuse2fs`, as the existing doctor
  test uses, so the mount probe refuses by name): `state_dir` reported
  present at mode 700 because the existing doctor created it, bundles
  and attempts named missing and still absent. Default doctor without
  `--config` byte-identical.

Explicitly not slice 1, each gated: admission disk floor or
`statvfs` refusal (an owner number and a shared-filesystem policy —
whose free bytes may a worker claim?); scratch-byte measurement
(final bytes are cheap, peak needs sampling or a quota filesystem,
and either changes what a terminal reason carries; section 3's cold
measurement should say which it needs before code guesses); bundle
cache reserved in admission (changes shipped capacity semantics);
image-GC wiring; any tier, `privileged`, or cache config field.

### Decisions still needed

The original list stands, minus the device code shape, plus: governed
device cgroup proof versus an ungoverned device box; host-profile
compiler-wrapper inheritance (scrub, refuse, or whole identity, with
#3067 kache-store-identity); admission disk floor and shared-filesystem
claim; peak versus final scratch measurement and the one cold consumer
job that sizes it; normalisation-on if the kache measurement only pays
that way; device cacheability before cache wiring. Slice 1 above needs
none of these.

### Slice 1 built, 2026-12-15

[spacecraft-preview] Implemented in farmd 0.11.0, with one ordering
departure from the contract above recorded below. Authored light and
unrun; integration then ran only the exact doctor tests (6 unit, 2
binary) and clippy on the farmd lib, binary, and that test, all green
— no gate or live doctor — and this issue stays open on the decisions
above regardless. `doctor --config` prints read-only storage
lines (`rs/farmd/src/doctor_storage.rs`) for `state_dir`, bundles
(quota or off), attempts, and each distinct profile `storage_root`
with the profiles sharing it, plus a podman or docker profile
without one named as the runtime's resolved store (that profile's
report names it when the runtime answers), shared and unbounded;
the contract's "already in that profile's doctor report" premise is
false for an oci-runner (no `storage_root` is possible and its report
resolves no store), so its line says the store is not configured and
farmd does not resolve it, unbounded, jobs refusing anyway. Present
or missing with `st_dev` and `statvfs` capacity and available bytes through
`image_gc.rs`'s one wrapper (its reading errors generalised to
`filesystem-statvfs` / `filesystem-path`; the GC policy stays
unwired), and the arithmetic once. The ordering departure: the
contract above said after the governor lines, but the lines as built
and cold-reviewed print before the governed quota probe, which since
#3079 farmd-doctor-state-permissions may create an absent `state_dir`
mode 700, so "missing, never created" holds for the lines and
`missing` is the state as found, not a claim about doctor whole (the
contract's governed `disk_quota: "none"` and absent pinned `fuse2fs`
fixtures cannot load a config at all, so neither is tested). One
reading the contract did leave to the builder: the bounded
worst case is priced as `disk_bytes + bundle_cache_bytes` where
attempts and bundles share a `st_dev` and as its two parts where a
mount splits them or an identity is unreadable (need-aware: cache
off prices attempts alone, and a readable part is never discarded
for the other part's unknown), with an attempt whose custody was
never proven removed named outside it beside checkout, setup, log, and the image
store. `storage-available-under-worst-case` and
`storage-available-unknown` are findings only — the function returns
lines, no verdict — nothing walks a tree, and there is no
compiler-cache or environment line. Fixture tests (governed
cache on at and one byte under the sum, cache off, ungoverned wording,
missing `state_dir` from its ancestor and not created, shared versus
distinct roots, profiles without one including an oci-runner with an
explicit binary, a split filesystem, unreadable `statvfs`, and
cache-off unreadable bundles with ample and tight attempts), bare
doctor pinned byte for byte through the binary, and a missing-tier
config doctor that neither creates nor fails. Docs in the help, user
guide, operations, quickstart, and changelog. Not slice 1 and not built: admission disk floor, scratch
measurement, cache reserved in admission, image-GC wiring, any tier,
`privileged`, or cache config field.

### Slice 2 built, 2026-12-15

[spacecraft-preview] The issue named no slice 2, and every follow-up
it listed after slice 1 is gated (below), so the decision-free slice
taken is the one tier identity the code itself was violating:
`prune_attempts` treats a child of `state_dir/attempts/` with no
custody record as a finished attempt and removes it past the newest 20 (governed, past
the retained budget sooner), yet nothing stopped a profile putting
its `storage_root` there. Farmd 0.12.0 (breaking below 1.0, hence
minor). Authored light and unrun; integration then fixed the
cold-review MUST below and ran only the exact loader test and farmd
clippy (all targets, warnings denied), all green — no gate or live
worker at that point. A configured `storage_root` overlapping
`attempts/` or `bundles/` in either direction — a store over `state_dir` puts
attempts inside the runtime's tree, and `bundles/` is the bundle
cache's even with the cache off — or nesting inside a distinct
configured store now refuses the config at load as
`storage-tier-overlap`, before doctor, health, or the worker can
act on it and after every profile-shape refusal, so those keep
their names. Paths resolve through their longest existing ancestor
canonicalised, the missing rest read lexically (`missing/../attempts`
included): a symlinked store is judged where it lands, a dangling
symlink or other existing-but-uncanonicalisable component refuses
as `storage-tier-unresolvable` rather than reading as a plain
missing tree — only `NotFound` is plain missing, so a component that
cannot even be inspected (a symlink under a no-execute directory, a
file where a directory should be) refuses by that name too, and
that is identity at load, not a proof about later symlink swaps. Deliberately untouched: a sibling under `state_dir`
(`state_dir/podman`) shared exactly by several profiles under two
spellings, a name that merely has `attempts` as a prefix, and a
profile with no `storage_root` (the runtime's own store stays
doctor's to name; checking a path the config never chose would need
a runtime probe in the loader). One loader test through the real
`load_config` covers each overlap direction, the symlink, dangling,
and `..` spellings, the no-execute and file-in-the-way components,
nested stores, and the ordinary layouts. Docs in the worker help,
user guide, operations, and changelog. No config field, wire, admission, or device change, and
devices stay explicit and default-empty with no `privileged` field.

Still the owner's, undecided here: governed device cgroup proof
versus an ungoverned device box; host-profile compiler-wrapper
inheritance (scrub, refuse, or whole identity, with #3067
kache-store-identity); the admission disk floor and whose free bytes
a worker on a shared filesystem may claim; kache normalisation-on if
the measurement only pays that way (and the manifest change that
would be); peak versus final scratch measurement and the one cold
consumer job that sizes it; device cacheability; and the original
machine, credential, linger, and operator list. The admission floor
is the natural next code slice once its number and shared-filesystem
claim are decided; inventing a default here would have decided them.

### Slice 3 built, 2026-12-15

[spacecraft-preview] Slice 2 as landed (`987f57576`, on slice 1
`396245fde`) kept a configured store out of `attempts/` and
`bundles/`, but returned before resolving either tree when no
`storage_root` was configured, so the two farmd tiers themselves
could be one tree under a pre-existing symlink — `attempts/` onto
`state_dir` puts `bundles/` among the children `prune_attempts` may
remove as finished attempts, and the bundle directory's own proof
says nothing about where `attempts/` lands. Farmd 0.13.0 (breaking
below 1.0, hence minor), authored light and unrun: no cargo, gate,
or live worker or doctor. A proven overlap of the resolved
`attempts/` and `bundles/` trees in either direction now refuses
the config at load as `storage-tier-overlap`, host-only and cache
off included, through slice 2's one resolver. Only the proven
overlap is new: with no configured store to judge, an unresolvable
tree keeps doctor's unreadable finding (slice 1's symlink-loop
fixture still loads) and the worker's startup and bundle-directory
proofs, rather than failing a load that would hide the rest of the
report; a configured store keeps slice 2's fail-closed
`storage-tier-unresolvable`. A missing `state_dir` and `attempts/`
symlinked to a separate scratch tree stay ordinary. Path identity
at load only, as slice 2: later symlink swaps and bind mounts
proving one inode under two paths are not claimed. One loader test
through the real `load_config` covers one tree under both names,
each tree inside the other, `attempts/` over `state_dir` with
`bundles/` uncreated, and the ordinary and unresolvable layouts.
Docs in the worker help, user guide, operations, and changelog; no
config field, wire, admission, or device change, and devices stay
explicit and default-empty with no `privileged` field.

Still the owner's, unchanged and undecided here: the admission disk
floor number and whose free bytes a worker on a shared filesystem
may claim; governed device cgroup proof versus an ungoverned device
box; host-profile compiler-wrapper inheritance, with #3067
kache-store-identity; kache normalisation-on if the measurement
only pays that way; and the rest of the list above. After this
slice the remaining code in this issue is gated on those decisions
or their measurements, the admission floor first.

### Kache/target sharing slice, designed 2026-12-15

[spacecraft-preview] Design only, read against `origin/main`
`104635674` plus slice 3 above; no code, build, live box, or daemon
touched, and no kache in farm v1 stands. This belongs here, not in
#3067 kache-store-identity: that issue owns one-store/one-daemon
identity, writer attribution, the GC trigger from source, and orphan
retirement, all prerequisites below, while the cached-dev tier,
admission, and credit are this tracker's. The unwired
`manifest.rs` `cached-dev` contract is the identity half only.
Nothing else it needs exists: worker `Profile` has no mode or
environment, no `ProfileManifest` is derived or fingerprint
advertised anywhere, `slots` is a count with no slot identity in
`RunningJob`, containers get exactly `/work` + `/checkout:ro` plus
thread caps over the image environment, and no report, replica,
ledger, or farm result cache carries `ResultCredit`. Wiring is
therefore not "add two mounts"; the slice below is the smallest
honest whole, and it is gated, not next.

#### The measurement comes first, and may kill it

No wiring code is decision-free before this, because sections 1/4
gate it on a hit measurement and the owner picks box, workload,
image, and the pass threshold in advance (a threshold chosen after
seeing the numbers is not one). Run it outside farmd, in the exact
proposed shape — rootless Podman, network `none`, read-only root,
fresh read-only `/checkout`, store at `/cache/kache`, target at
`/cache/target`, pinned image carrying the wrapper, all three
switches off (below), a disposable store under its own custody unit,
never a box's live store. Three hypotheses are on trial, none is
evidence yet:

1. **Relocation.** Slot boxes bind a store at its host path, where
   the client reaches the daemon socket under `<store>/run`. Farmd
   would mount it at `/cache/kache`: whether client, `kache.toml`,
   socket protocol, and host daemon agree about a store neither
   side names alike is unknown. Failure is a stop, not a licence to
   mount the host path (that leaks layout into every job and
   rewrites the manifest) or to start a daemon in the container.
2. **Exact paths pay with normalisation off.** Fixed `/checkout`,
   `/cache/target`, and `/work` make path-sensitive keys identical
   across slots and submitters in principle, unlike the 1-in-78 slot
   measurement. Embedded host, store, or runtime paths may still
   defeat it; diagnose those before reaching for normalisation.
3. **A persistent target is worth anything over a fresh checkout.**
   Every attempt clones and checks out anew, so source mtimes are
   newer than the retained target and cargo may call everything
   dirty and lean entirely on kache. If so, the target is disk,
   locking, and residue bought for nothing, and the slice shrinks
   or dies — farmd does not rewrite checkout mtimes to rescue it
   without its own correctness design.

Cells, each labelled with exactly what was warm, set-up timed
apart, one exclusive box at a fixed CPU declaration: plain cold
twice (the nondeterminism control: no wrapper, store mount, or
`KACHE_*`, but the same `/cache/target` mount, mount options, and
`CARGO_TARGET_DIR` as every cached cell, a fresh target each time,
else embedded paths and output hashes are not comparable); kache
cold (fresh store and target); same commit, fresh checkout, warm
target and store; same commit, fresh target, warm store; that cell
again from a different host slot/submitter directory at the same
mounts (the sharing cell); a one-file or next-commit change; and
two concurrent slots, cold and warm. At least three repeats where
the state can be reset, spread reported, no single-run claim.
Dependencies are settled before any cell, at network `none`:
vendored in the checkout or pre-seeded in the image, the profile
argv's offline/frozen spelling named, and `CARGO_HOME` — path,
writability, and contents — identical in every cell and in neither
target nor store; a workload that must download is ineligible, and
the wiring below generates no `CARGO_HOME`. Per cell: wall time;
payload CPU from its cgroup and daemon CPU/RSS separately (the
daemon is outside the job cgroup, so job CPU "saved" without it is
accounting fraud); rustc invocations and kache hits/misses with
that denominator stated (build scripts are not cached and not in
it), from a stats source identified without a bare kache invocation
that can self-spawn a daemon; store and target apparent and
allocated bytes (reflinks make apparent a lie in one direction);
exit code and declared-output hashes against the plain cells;
image digest, toolchain and kache client/daemon versions,
filesystem, and whether reflink actually happened. Hash equality
gates only the outputs the two plain cells agree on (nondeterministic
outputs are named before the cached cells run, not excused after).
A warm store that does not beat plain beyond the spread, a hit rate
under the pre-set threshold, output disagreement beyond that
control, or daemon CPU eating the wall win ends the slice here.

#### First wiring slice, if earned: exact shape

One shape only: ungoverned rootless Podman, network `none`, no
`CONTAINER_HOST`, no devices, non-empty `allowed_submitters`,
digest-pinned image. Every other *spellable* shape refuses by name
at config load and is rechecked at plan, as devices are: governed
(the target is outside the ext4 `/work` and the daemon outside the
job cgroup, so both hard bounds would be fiction), host, Docker
and the OCI runner (unproven with a socket-bearing store),
egress/host, devices, empty submitters; `CONTAINER_HOST` is
runtime state, so the probe snapshot below withholds under it
instead. HTCondor gets neither cache on both its real surfaces
(startd attributes and the node recheck), as devices already do,
never silent omission. Hermetic, `buck-re`, and donor are not named
config refusals and no test is promised for them: worker `Profile`
gains no mode field (a profile without `cached_dev` simply has no
cache), and `buck-re` and donors are unbuilt systems with nothing
to spell. A job names a profile, never a store, target, wrapper,
or switch; no wire field lets a submitter widen, opt into, or key
a cache.

- **Config, operator-only, default absent.** Worker-level
  `kache_store: {path, id, daemon_unit, trigger_bytes}` and
  `cache_target_bytes` (the whole target pool); profile-level
  `cached_dev: {wrapper, target_max_bytes}`. Mounts are not
  config: `/cache/kache` and `/cache/target`, fixed, or exact-path
  sharing is per-operator luck. One store per worker is what farmd
  can enforce; one per filesystem stays an operator assertion
  checked only as far as #3067 kache-store-identity can see
  (same-uid daemons), and is said that way. Closure at load, all
  by name: store, pool, and at least one `cached_dev` profile are
  all-or-none (a cached profile without either, and a store or
  pool with no cached profile, both refuse — no reserved pool or
  advertised reduction for a cache nothing can use);
  `cache_target_bytes` in `1..=disk_bytes` (so a cached worker's
  `disk_bytes` is non-zero, itself at most 2^55), `trigger_bytes`
  — the budget including the eviction trigger, required, because
  a nominal budget is not a cap — in `1..=2^55`, and
  `target_max_bytes` in `1..=cache_target_bytes`, inside
  `manifest.rs`'s 2^55 target cap by construction; every later sum
  (reservations, walked bytes, doctor arithmetic) checked or
  saturating, overflow read as over the ceiling, never wrapping.
  The store `path` is absolute and mountable (no `:` or `,`, the
  refusal attempt paths already get at plan, here at load, the
  resolved `cache-targets/` path judged the same way), and `id`,
  `daemon_unit`, and `wrapper` pass `manifest.rs`'s own rules at
  load — reused, not copied — not first at fingerprint time, when
  only a claimed attempt would learn it. Overlap is all pairs, not
  the store joining a rule the other trees escape: with a cache
  configured, `attempts/`, `bundles/`, `cache-targets/`, the kache
  store, and each distinct configured `storage_root` are
  pairwise disjoint as `resolved_tier` resolves them (symlinks
  as far as they exist,
  unresolvable failing closed as slice 2 does with a configured
  store), either direction, equality included — profiles sharing
  exactly one `storage_root` the sole exception, as today. That
  catches a `storage_root` or a symlinked `cache-targets/` landing
  on any other tree, which slices 2/3 (attempts, bundles, roots)
  do not; uncached configs keep slices 2/3 exactly, and enabling
  a cache later is judged then. Identity at load only, as there:
  later symlink swaps and bind mounts are not claimed.
- **Custody and probe.** Farmd never creates, starts, prunes,
  repairs, or invokes kache or its daemon. A probe snapshot on
  the device probes' contract — refreshed at most every 60 s,
  invalidated by a per-attempt failure, no cache configured
  probing nothing — withholds cached profiles from the
  advertisement while it fails, so no attempt burns. The probe,
  never a kache call: no `CONTAINER_HOST`; the store itself a
  directory by `lstat`, not a symlink, with `kache.toml` a regular
  file and `run/` a directory (contents and socket deliberately
  not read: farmd has not modelled either); and the custody unit
  active by one bounded `systemctl --user` call (2 s; absent
  binary or user manager, timeout, and non-active are distinct
  named failures, not an assumption). Admission rechecks the
  snapshot, and a fresh recheck before spawn that fails is
  could-not-run by name and invalidates the snapshot, never a
  plain build over a wrapped target and never the default store.
  That is weaker than the fd+env identity in the shipped Python
  doctor (`py/wrkslots/kachedoctor.py`, #3067
  kache-store-identity's first slice — its issue text does not
  name that mechanism) and does not reimplement it in Rust: a unit
  active beside a directory is not proof the daemon serves it, so
  the slice waits for that issue's identity to be settled on the
  box, and says so in doctor.
- **Identity, fingerprint, mounts.** Two extra mounts and eight
  variables change what a job can observe, so the wiring slice
  bumps `SANDBOX_VERSION` 2 to 3, as its own rule requires —
  mode-in-fingerprint is not an exemption, since the recipe
  (mount options below included) is exactly what the version
  names, and every fingerprint changes once, said in the
  changelog. The mounts, in the plan-vector contract beside
  today's `/work:rw` and `/checkout:ro`, exactly
  `<store>:/cache/kache:rw,exec,nosuid,nodev,rprivate` and
  `<target>:/cache/target:rw,exec,nosuid,nodev,rprivate`
  (canonicalised sources; `exec` because cargo runs build scripts
  and loads proc macros out of the target, and trusted code
  already has an exec `/work`; the measurement runs these options,
  so Podman's accepting them is proven, not assumed). After image
  preflight, farmd derives the local `ProfileManifest` — executor,
  resolved platform and digest (next), argv with
  `{checkout}`/`{work}` expanded (`{job_id}` refuses a cached
  profile at load), the eight generated variables below (per-job
  thread caps stay out, below), network, pids, empty devices and
  capabilities, seccomp, sandbox version 3, and the `cached-dev`
  payload — and fingerprints it; advertising fingerprints or job
  manifests is not this slice. Digest and platform come from the
  one preflight `image inspect` object, never from splitting the
  configured `name@sha256:...`: `Digest`, `ManifestType`, `Os`,
  `Architecture`, `Variant`. `ProfileManifest` wants the resolved
  per-platform manifest for an index, and inspect today reads
  arch/os only, so the first slice refuses the ambiguity instead
  of resolving it: a cached profile's pin must inspect as a single
  image manifest (the exact `ManifestType` strings and index-pin
  inspect behaviour pinned by fixture in the measurement; an
  index/list, absent, or unknown type refuses by name, the
  operator pinning the per-platform manifest digest directly),
  `Digest` present, well-formed, and equal to the pin (not `Id`,
  not a `RepoDigests` echo), and platform
  `linux/<normalised Architecture>` plus `/<Variant>` where
  inspect reports a non-empty variant, a
  malformed variant refusing. Non-cached profiles keep today's
  preflight, index pins included. The image digest is the toolchain
  and wrapper identity, no more: a checkout selecting another
  installed toolchain, kernel and CPU features, runtime version,
  per-job thread caps and CPU set, the host daemon's version and
  `kache.toml` contents, and store contents are all outside it.
  The operator rotates the store `id` when daemon or config
  changes (a new fingerprint, so new targets); farmd does not
  hash a config it has not modelled.
- **Environment, exactly eight generated variables** over the
  thread caps: `RUSTC_WRAPPER` (the profile's absolute image path
  ending `/kache`, manifest rules), `KACHE_RUSTC_PATH_NORMALIZE=0`,
  `KACHE_CC_PATH_NORMALIZE=0`, `KACHE_BUILD_SCRIPT_CACHE=0`,
  `KACHE_CACHE_DIR=/cache/kache`,
  `KACHE_CONFIG=/cache/kache/kache.toml`,
  `KACHE_RUNTIME_DIR=/cache/kache/run`, and
  `CARGO_TARGET_DIR=/cache/target`. Worker environment already
  cannot leak into a container (only `--env` thread caps are set),
  but the image's own environment can: preflight inspection
  refuses a cached image setting `RUSTC_WRAPPER`, any `KACHE_*`, or
  `CARGO_TARGET_DIR` by name, rather than overriding some and
  inheriting an unmodelled switch. Non-cached containers are
  unchanged (an image wrapper there reaches no host store), and
  the host-profile leak — a host payload inheriting the unit's
  wrapper into a default or shared store — is not fixed or decided
  here; it stays the owner call with #3067
  kache-store-identity, and a cached slice must not be sold as
  closing it. Trusted payload code can of course unset all of this
  and write the store directly, `kache.toml` and other submitters'
  entries included: the environment is a default for trusted code,
  not a boundary, and a box whose submitters must not poison or
  observe each other does not enable it.
- **Slot and target.** Admission, under the accounting lock, assigns
  the lowest free slot in `0..<slots` to every running job, held
  exactly as custody is: unproven custody keeps slot, resources,
  and target until a successor reaps it. The target is
  `state_dir/cache-targets/<hash>/target`, the hash over a domain,
  slot, profile fingerprint, and the authenticated submitter —
  never a payload, job id, commit, or profile name, so two names
  for one manifest share and no two live attempts or submitters
  do. Beside the mount, never inside it: a farmd record (slot,
  fingerprint, submitter, last use, root device/inode, holder and
  its reserved bytes; atomic, like every custody record) and a
  lock file. A retained root from a larger `slots` or a dead
  fingerprint is evictable residue, not an error. State moved to
  another CPU or filesystem invalidates the unstated half of the
  fingerprint: the operator clears `cache-targets/`, doctor says
  so, farmd does not detect it.
- **Concurrency.** The store's concurrency is the daemon's; farmd
  adds no store lock, which would serialise the thing being bought,
  and the two-slot measurement cell is what proves concurrent
  clients. The target is farmd's: an exclusive non-blocking
  `flock` from preparation until custody is proven and the
  post-check done, plus a holder (job, generation, reserved
  bytes) in the record. The record order is the proof: holder
  first, then the attempt's `container.json` (which `executor.rs`
  already writes before spawn), then spawn — a spawned container
  therefore had both. In process the holder clears only on proven
  removal or proven non-spawn; the lock dies with a panicked
  thread, the holder and the running entry do not. Start-up
  reconciliation, in the reap pass and before retention or any
  claim (`reap_recorded` reporting which attempts it proved, not
  file absence alone — a proven record whose unlink failed is
  still settled): a holder whose attempt the reap proved removed
  clears; a holder with no `container.json` when scanned clears
  too, because it is provably either a crash between holder and
  container record, which precedes spawn, or records already
  discarded on proven removal or non-spawn (retention spares
  record-bearing attempts, so a pruned directory is no third
  case), last use left unstamped so a crash refreshes nothing; a
  holder beside an unproven or unparsable container record, or a
  malformed holder, refuses the start by name, as the reap already
  does. A successful restart therefore holds no root and re-adds
  no reservation: each retained root is counted exactly once,
  by its walked bytes in the pool pass below, while in process an
  unproven attempt counts exactly once the other way, by its
  reservation and never its root bytes. Candidate lock contention
  is a second worker on one `state_dir` or a bug (ungoverned farmd
  holds no state lock today): refused by name under the pool latch
  below, never waited on locally. Cargo's own target lock is
  inside the mount and is not custody.
- **Disk, advertisement, admission, GC.** Neither cache is
  hard-bounded while a job runs, and there is no worst-case byte
  sum to inherit: cached is ungoverned-only, so slice 1's governed
  `disk_bytes + bundle_cache_bytes` does not transfer —
  declarations are accounting, checkout/setup/log and 20 retained
  attempt directories are unbounded, the bundle quota sits
  unreserved beside (unchanged, its reservation still gated, no
  joint cache-plus-bundle bound claimed), and target and store can
  exceed their ceilings while running. All that is said is the
  accounting: running declarations admitted against
  `disk_bytes - cache_target_bytes`, plus the pool, is
  `disk_bytes` of accounting and no bound on bytes present. The
  store stays outside `disk_bytes`; doctor names `trigger_bytes`
  beside the state arithmetic where store and state share an
  `st_dev` and apart where they do not, never as a hard worst
  case, reflink possible only in the first case and promised in
  neither. No `statvfs` admission floor is invented here: whose
  free bytes a worker may claim is still the owner's.
  `advertise()`, which today sends total and free `disk_bytes`
  unreduced and knows no pool, sends the reduction instead: total
  `disk_bytes - cache_target_bytes`, free that minus running
  declarations, cached and non-cached alike (a job declaring more
  than the reduction never fits this worker; that is the pool's
  price, said in help). Admission refusal alone is not the
  device-style shape, so a cached profile is advertised only
  while the probe snapshot passes, live-plus-unproven reservations
  plus that profile's own `target_max_bytes` fit the pool, and no
  pool latch (below) stands against it; retained evictable roots
  are not counted there, the pre-spawn pass being what evicts them.
  Withholding the last profile is legal: `validate_ad` learns an
  empty profile list with `can_claim: false`, which it rejects
  today. Admission, under the accounting lock, rechecks snapshot
  and reservations and reserves `target_max_bytes` in the running
  entry, refusing (requeue, no attempt burned) where reservations
  plus the candidate exceed the pool. Before holder or spawn,
  under a pool lock that only ever try-locks other roots: the
  candidate root over its ceiling, unwalkable, recordless (never
  held — the holder lives in the record), or no longer matching
  its recorded identity is deleted whole and remade (cargo has no
  safe partial GC; symlinks are never followed and a swapped root
  is unlinked, not emptied, the walk is bounded, apparent bytes
  price it, conservatively under reflink), then
  least-recently-used evictable retained roots go whole until the
  remaining retained bytes plus reservations fit the pool — every
  live or unproven root its reservation only, the candidate's
  included, never also its bytes. Locked-without-a-reservation,
  malformed-record, or unpriceable retained roots and a failed
  deletion are un-evictable, and if the candidate's own lock is
  contended or the pool still does not fit
  the outcome is named, not a spawn over the pool: `refused`
  (the server requeues and `consumed_attempts` excludes it, so no
  attempt burns; could-not-run stays the probe's failure), slot,
  reservation, and lock released, and that profile latched out of
  the advertisement until the next 60 s snapshot refresh, a
  reservation release, or restart — claim/refuse churn bounded to
  once per refresh, not once per poll. After proven removal the
  same ceiling/identity check deletes an over-ceiling root whole
  or stamps last use by farmd, not read off a target the payload
  could touch. Cardinality is the pool's, not the profile's:
  slots x fingerprints x submitters roots at `target_max_bytes`
  each is exactly the unbounded sum the pool exists to refuse.
  Store eviction is never farmd's — no prune, no nudge, no budget
  rewrite — and a full store is the daemon's named failure, not a
  plain-build fallback.
- **Credit, server-known at claim or not at all.** Dev-only in a
  comment credits nothing, and a worker-reported report field is
  little better: `ReportBody`, `Attempt`, and `ProfileAd` carry no
  cache or credit today, an omitted field would read as ordinary,
  and server-made terminal records would have no source. One
  optional field, `credit: "dev-only"` (the only value; absent is
  ordinary, serialisation skips absence), in three places.
  `ProfileAd` carries it from the worker's configured profile —
  `validate_ad` refusing an unknown value, and dev-only beside a
  governor or a network but `none`, the part the server can check
  — and claim stamps it durably into the `Attempt` it creates,
  copied from the matched advertised profile before the job is
  saved or granted. The worker checks the stamp against its
  configured profile before admission (cached if and only if
  dev-only) and runs nothing on a mismatch, so an omission bug or
  a server that never stamped cannot run a cached job as ordinary.
  `ReportBody` echoes the stamp and the server refuses a report
  whose credit differs from the attempt's, absent on a dev-only
  attempt and present on an ordinary one included, before any
  outcome is recorded; lease loss and cancellation need no report,
  the stamp already being in the record they close. A submitter
  cannot set or clear it (`SubmitBody` gains no field, under
  `deny_unknown_fields`), the submitter sees it on the attempt,
  and any later farm result cache, replica, or ledger refuses a
  result whose producing attempt is dev-only, however many
  replicas agree. Compatibility, settled here: an old worker to a
  new server advertises, is stamped, and reports absent
  throughout — ordinary only, it has no cached profile to claim
  with; old job and worker records default absent and re-serialise
  unchanged; a new uncached worker to an old server sends no new
  field anywhere and is byte-compatible; a new worker whose
  advertisement carries dev-only is refused by an old server's
  `deny_unknown_fields`, so rollout is server first and the worker
  never degrades by omitting the field (a withheld cached profile
  is simply not granted, and the stamp check stands behind it);
  an old binary reading a record that carries dev-only refuses it,
  so downgrade after the first stamp is unsupported, said in the
  changelog. Until all of that lands in the same slice, there is
  no cached profile.

#### Normalisation on is a different slice and a manifest change

All three off is the only first slice. If the measurement pays
only with normalisation on, that is the owner decision this issue
already holds, and it is not relaxing `KACHE_OFF_VARS` to accept a
`1`: path normalisation lets the store answer for a path the job
did not run at, which is a trust statement about every writer the
store has ever had, slot builds included. It lands, if at all, as
an explicit modelled term in the mode with a profile-schema bump
(so fingerprints and therefore targets separate by construction,
not by an environment value a validator happens to allow), rustc
and C normalisation decided and measured separately, and
`KACHE_BUILD_SCRIPT_CACHE` staying `0` in every case — a cached
build script is undeclared code execution from a mutable store,
not a normalisation knob. Cross-project sharing is #3067
kache-store-identity's pair measurement; fixed farm mounts may
make the whole question moot here, which is a reason to measure
before deciding it.

#### Proof, stop lines, and what is whose

Fixture proof, no daemon invoked: every spellable config refusal
above by name (each executor, network, governed, device, empty
submitters, `{job_id}`; all-or-none store/pool/profile, zero and
over-cap pool, trigger, and target bytes, relative or
`:`/`,`-carrying store, bad id/unit/wrapper at load; all-pairs tier
overlap, a `storage_root` and a symlinked `cache-targets/` on each
other tree included), HTCondor's two surfaces, and no fixture for
a shape that cannot be spelled. The exact plan vector (two extra
mounts with their options, eight variables, byte-identical plan
where no cache is configured) and the `SANDBOX_VERSION` 3 pin;
inspect fixtures for the single-manifest digest, an index pin
refused, platform variant present and absent, and
image-environment refusal. Advertisement disk total and free
reduced by the pool, per-profile pool and probe withholding, the
empty-profile `can_claim: false` record, `CONTAINER_HOST` and
probe-down withholding with no plain fallback, and pre-spawn
could-not-run. Claim-stamped credit: dev-only stamped from the
advertisement, a report that omits, adds, or changes it refused, a
stamp/profile mismatch running nothing, lease loss and
cancellation closing a stamped attempt, old worker and old records
absent throughout, uncached new-to-old byte-identical, and an
unknown credit refused. Slot assignment and custody hold, target
key separation (slot, fingerprint, submitter), lock contention,
reservation admission, whole-root LRU and over-ceiling eviction
sparing reserved roots, the un-evictable pool (`refused`, no
attempt consumed, profile latched, churn bounded), and restart:
holder without a container record, holder proved by the reap,
holder beside an unproven record refusing the start, and each
retained root counted once. Live proof is the measurement cells
re-run through farmd on one box, two slots included, plus residue:
after success, failure, timeout, cancellation, and worker loss the
only residue is the named target and store entries, bounded as
above between attempts and not while running. Doctor gains the
store and pool lines (paths, `st_dev`, trigger and pool bytes, root
count) without walking targets or invoking kache; help, guide,
operations, and changelog in the same commit, version bumped.
Stop lines: relocation fails; warm does not beat plain; the target
is all dirty and kache alone does not pay; daemon CPU or disk is
the win; identity on the box is unsettled (#3067
kache-store-identity); credit cannot ride the wire; or the only
paying shape is governed, Docker, host, a device, or normalisation
on — each is a new design and decision, not a flag in this slice.
Device cacheability stays unsettled by refusing devices here.

Not decision-free, and not claimed so: the credit wire and its
server-first rollout, the `SANDBOX_VERSION` bump, reduced
advertisement, and the un-evictable-pool refusal are design
decisions, settled above rather than left to whoever wires it.
What remains once the measurement earns it and the operator
supplies the config numbers needs no *further* owner number,
threshold, or trust call — all three switches off, ungoverned
Podman at `none`, trusted named submitters, dev-only, pool inside
`disk_bytes` accounting, no floor invented. Still the owner's:
whether and where to measure, the threshold, and the workload;
normalisation on; the host-profile wrapper leak; the admission
disk floor; governed or device caches; and enabling it on any
given box, submitters named. Nothing here authorises the code, and
the admission floor is still the natural next slice in this issue.
