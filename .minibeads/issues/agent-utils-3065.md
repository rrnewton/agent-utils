---
title: 'passive-worker-tiers: storage tiers, explicit devices, and build scratch for a passive farm worker'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-14T21:46:08+00:00
updated_at: 2026-12-15T11:59:01+00:00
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
