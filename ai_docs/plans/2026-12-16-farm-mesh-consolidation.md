# Farm, dagrun, store, and mesh: one owner per contract

[galaxy_preview_int] Written 2026-12-16, after an audit of main and the
in-flight work for #410 farm-ci-local-cross-host, #411
distributed-dag-partitioning, #412 lan-peer-mesh, and #413
farmd-static-binary, beside #3114 distributed-dag-partitioning, #3115
mesh-relay-auth, #3116 farmd-static-binary, #3117 farmd-client-core, and
#3119 store-transfer-routes.

The live code is mostly one system. The unwired contracts are where
generations can pile up, because a later slice can build a second version
of work that already has a name. This note gives each contract one owner
and says what proof retires each loser. It doesn't delete anything by
itself.

**No new mesh daemon or content-addressed store lands without replacement
proof.** Replacement proof means the new path carried the same bytes,
messages, or jobs as the path it replaces, under the same trust rules,
and the deleting slice removes the loser in the same commit. A design
note, a loopback spike, or a faster benchmark isn't proof. Caches aren't
that kind of duplicate, though, and an earlier draft of this note framed
them wrongly: one central caching filesystem holds several separately
owned directories, so cache wiring lands there rather than picking a
winner among them.

## Who owns what

| Contract | Owner | What stays out |
|---|---|---|
| Live job record | `rs/farmd/src/lib.rs` | A second record in the manifest |
| Computation identity | `rs/farmd/src/manifest.rs` | Scheduling fields in the action key |
| Graph and artifacts | `rs/dagrun-model/`, `py/tests/artifact_bundle.py` | Commands in farmd jobs |
| Bulk bytes | `store-transfer-manifest/v1`, moving to a shared crate | Claims, leases, ledgers, receipts |
| Upload authorization | `rs/farmd/src/quarantine.rs` | Trust decisions in any store |
| CI evidence | `rs/local-ci-hub/` | A farmd ledger |
| Caching filesystem | One central btrfs filesystem per host | Per-system cache trees |
| Cache directories | Each owner: slots/agents, kache's coordinator, farmd leases | Shared retention or credit |
| Compiler cache | kache, in the long-lived coordinator's directory | A farm-only store |
| Scheduling | HTCondor across hosts, dagrun inside a graph, reference locally | Admission, which the box decides |
| Data tier | Classification in bilateral matchmaking, before transfer | Trust in Condor, which isn't the boundary |
| Messages and presence | `rs/agent-teams/` | Bulk bytes in messages |
| Display | `health.rs` decides, `dashboard.rs` and `tray.rs` draw | A second poll or vocabulary |
| Static binary | `.github/workflows/farmd-static.yml` | Release shell scripts |
| Reminders | `rs/tick-hub/` | Presence, spools, listeners |

## The manifest is derived, never populated beside the job

Nothing outside tests constructs a `ProfileManifest`, `JobManifest`, or
`ResultManifest` today, and `ProfileManifest` restates `Profile` and
`Executor` field by field. Each new executor knob therefore bumps an
unwired schema by hand.

The wiring slice builds the profile manifest from `shared::Profile` plus
the resolved image digest, platform, and environment, on the worker, and
advertises only its fingerprint. It derives the job manifest from
`SubmitBody` and that fingerprint. Live outputs widen from paths to
declarations once, in the wire slice that first needs `large`, with old
records reading as inline. A dagrun bundle arrives as content input: its
own manifest says what's inside, the transfer manifest names its bytes,
and `measured_bytes` stays a planning hint.

`buck-re` and content inputs stay frozen until a consumer exists. If
manifest wiring arrives without a Buck spike, the gateway payload goes
and only the credit distinction stays.

## Bulk bytes get one store, and farmd keeps authorization

Three shapes claim large outputs. `rs/farmd/src/host_store.rs` defines a
whole-object plugin with no caller, `rs/local-ci-hub/src/transfer.rs`
defines classified routes with no connector, and `manifest.rs` imagines a
`farmd/artifact-manifest/v1` that exists nowhere else. The reference
`blobs/` tree and the HTCondor `cas/objects/` tree hold live custody
underneath all three.

First, the transfer module moves whole into a shared library crate, before
any connector. Farmd shouldn't depend on the CI hub to move a bundle, and
the hub shouldn't gain keys, grants, and a listener. There are no callers
yet, which is why the move is cheap now.

Then the local content-addressed store and its connectors land there:
parallel BLAKE3 for new large blobs, a verified commit order, inventory,
materialization, and explicit prune, followed by the internal object
store, the direct LAN pull under a scoped grant, and external staging for
approved content. `StorageRef` names that transfer manifest, and the
imagined farmd artifact manifest disappears.

In the slice where a large farmd output first moves that way, the plugin
wire in `host_store.rs` is deleted and its authorization wrappers fold
into `quarantine.rs`. Nothing outside the crate can use that wire, since
no claim, report, collect, or CLI path reaches it. The live trees converge
last, by reading both: new writes go to the store, an explicit dry-run
command migrates, and an issue with a due date removes the old readers.
Cited evidence keeps a durable copy.

Trust doesn't move during any of this. Untrusted attempts keep one
quarantined upload per generation, with no store credential, no dedup, and
no presence question. A grant names one manifest for one enrolled
receiver. Internal-only content reaches no external route, however broken
the internal ones are.

## One central caching filesystem, several owned directories

The owner's design replaces the duplicate framing here. A generic central
btrfs filesystem on each host holds cache directories, each directory has
one owner at a time, and dual use through ownership handoff is the key
idea. Agents and wrkslots own their checkout and build-cache directories
while they're working in them, and a farmd job can take ownership of the
same directories for the duration of a job, so a warm target serves both
interactive validation and farm validation instead of each system keeping
its own. Kache is another instance of the pattern rather than a rival to
it: a long-lived coordinator owns the kache directory through its daemon
custody unit, and any agent or farmd validation whose target sits on the
same filesystem can be sped up by it. One substrate doesn't merge the
contracts, since slots, kache, adapter executables, and bundles keep
their own owners, retention, and credit rules. The per-project worktrees
image is a precursor; co-locating the target and kache directories is
what makes reflinks possible, and no farm-only image appears beside it.

Handoff is an exclusive lease, not a symlink and not a shared writable
tree. The originating slot is quiesced or the job takes a reflinked
snapshot it owns outright, there's never a second live writer, and the
job still verifies the exact commit, tree, and cleanliness before
building rather than trusting the provenance it was handed. Keeping the
checkout and its target together matters, because a fresh clone's source
mtimes are newer than a retained target and cargo may call everything
dirty. Transfer stays inside one trust domain, so untrusted execute
boxes get no cache directories at all.

Detection is opportunistic, and the profile only gives permission. A
profile may allow an old target, kache, or both, while the worker decides
the attempt's actual mode when it claims the job. It uses kache when
kache is configured and available on the same filesystem as the target:
the store is named in configuration, the daemon unit is active, the
doctor's identity proof in `py/wrkslots/kachedoctor.py` shows that unit
serving that store, the pinned image carries both kache binaries, and
filesystem identity matches in the sense of `_same_filesystem` in
`py/wrkslots/cli.py`, since a
btrfs subvolume's `st_dev` can't answer that question. Otherwise the job
runs plain, with inherited wrapper and kache variables scrubbed and the
default store never used silently. Two existing custody rules bound the
fallback. Contradictory custody — an active unit whose store is missing
or whose identity doesn't match — refuses by name instead of hiding
broken setup behind a slow build, and a populated target keeps the mode
its marker records, because cargo doesn't rebuild when the wrapper
toggles. A kache target whose store is down therefore means a fresh
plain target, never a silent mode flip over the old one.

These runs are intentionally non-hermetic. The sandbox pokes holes for
exactly the named directories — the old target, optionally kache, and the
checkout they belong with — and the performance is worth it. `RunMode` in
`rs/farmd/src/manifest.rs` has lost the two rules this paragraph first
named for it: the mode is `cached` rather than `cached-dev`, it allows
either half alone with every check each half had beside the other, and
`ResultCredit::DevOnly` is gone. Ordinary CI credit and reproducibility
are separate questions now. `earns_full_ci_credit` counts a warm run
exactly as it counts a hermetic one, while `credit` keeps naming it
`NonHermeticCached`, because relabelling it reproducible would let the
action cache and the quorum inherit a claim nobody made.

The receipt is what the credit costs. `CacheReceipt`
(`farmd/cache-receipt/v1`) rides in the attempt and ledger row itself,
not in a ledger annotation that can't move derived state, and not in
`ResultManifest`, whose hash replicas vote on and which keeps naming
output content only. It records the actual mode and holes, where the
target came from and who owned it before and during the job under which
lease, the logical kache store with the doctor's identity basis and the
same-filesystem basis, or the closed reason kache wasn't used, plus the
cargo, kache, and rustc versions and the flags and allowlisted
environment that changed what was computed. A cached run without a valid
receipt refuses credit by name rather than counting quietly. A wrapped target whose store is down pokes neither hole, so that attempt records `plain-fallback` with both closed reasons and still counts; labelling it cached, or refusing it, would punish the only honest fallback cargo has. The
contract is tested and nothing is wired yet: no executor mounts a cache
directory, no lease hands one over, and no ledger row carries a receipt
today, so the wiring slice still owes all three.

Hermetic receipts still exist where the claim itself needs them:

- A farm action-cache entry, because the action key can't pin mutable
  cache contents and serving one job's warm result to another would
  launder them.
- Verification quorum, because replicas sharing a store share its
  failures and their agreement proves less than it says.
- Release and reproducible-artifact receipts, plus any consumer policy
  that explicitly demands a clean run, such as a merge-queue validator
  configured with `clean_ignored`.

Ordinary validation isn't automatically on that list; the merge queue
already keeps build caches in reused checkouts by default. Equality is
what keeps the trade honest. If cargo and kache are correct, a
non-hermetic run's outputs should match a plain run's, so the wiring work
measures that rather than assuming it: declared outputs hashed against
plain controls, with a plain-against-plain repeat to separate genuine
nondeterminism from a cache bug, and sampled shadow comparisons once the
mode is live. The first #410 farm-ci-local-cross-host measurement found a
warm store at 0.48s against 19.32s plain with every hash matching, while
the persistent target bought very little on top at that size; the
minutes-scale lane is still running, and no cell yet isolates an old
target without kache, so that combination is owed a measurement before
anyone claims its speed.

## Two backends, one vocabulary, and no fourth admission domain

The owner has since settled this one, and
`ai_docs/plans/2026-12-16-farm-ci-htcondor-replan.md` is the governing
note. Cooperation is assumed, so HTCondor in Podman containers — server
and clients both — owns the network, the queue, ranking, and dispatch
for the live pool, while farmd keeps profiles, the executor, and the
records. Workers split into two tiers by what data they may receive,
with classification judged in bilateral matchmaking before anything
transfers, and warm state feeds Rank as a preference rather than a
requirement. The reference backend stays as the executable specification
and the local fallback that needs no external system, which is
justification enough to keep it and none to grow it across a network.

Two gates this paragraph used to name are gone with the trust framing:
self-asserted collector identity doesn't block warm affinity among our
own machines, and HTCondor execute boxes aren't the untrusted tier any
more. The third gate stands exactly where it was. No intended-network
run exists, executor grants are unproven in the wrapper rather than
forbidden by tier, and each one earns its way in with a live proof.
What affinity advertises is still a fact about the central filesystem
rather than a flag: this host holds the handed-off directories, or a
proved kache store on the same filesystem as a target it can offer.

Merge-queue donors stay live and separate, because the queue owns
candidate state and landing. They are, though, where a shared store earns
its keep first, and they're the proof that command routes carry real work.
Admission keeps its three domains — the gate, dagrun memory admission, and
the farmd governor — while a partitioner reads those answers.

The partitioner extends dagrun's planners and the literature already in
`common/docs/dagrun/PLANNER_DESIGN.md`. Its first implementation is
offline and read-only, in one edition, with one fused local job always a
candidate and missing costs staying missing.

## Messages grow a spool before anything grows a daemon

#3115 mesh-relay-auth made the gate real: one relay hop, a key-authenticated
peer, private bodies refused, link health judged by age. Nothing produces
a trace yet, so the next slice is a durable spool and a pull verb under
that gate. Presence follows pull and a unique node identity, in that
order.

SSH gets measured before certificates get built. Forced-command routes
already authenticate callers, command routes already carry donor work, and
the LAN transfer design assumes a listener for one grant rather than a
standing daemon. Farmd's print-only SSH tunnel template is the one path
that shouldn't grow supervision and enrollment of its own: it either
becomes a forced-command route on the agent-teams pattern or stays clearly
labelled as an operator's own arrangement.

Scoped remote execution is a separate surface, with per-peer allowlists
and a durable audit record. It doesn't ride in on a transfer listener.
Enrollment should be one owner action that records a device and its
boundary, with each system holding its own key under that record, because
key separation is right and four ceremonies aren't.

## Display, distribution, and the placeholders

Health aggregates, the dashboard wraps one snapshot whole, and the tray
derives its state from that snapshot. Health's tray action ids and the
tray's own menu are two vocabularies, so the adapter slice keeps one. No
client crate appears before a Windows CI job can build it, and the static
musl workflow stays the only distribution recipe.

Four placeholders need a proof or a deletion, and none should gain a
feature first:

- `oci-runner` refuses every job because its limits aren't enforced. An
  outer cgroup or a deletion settles it.
- Docker and pasta egress are unproven live and labelled that way.
- `image_gc.rs` has policy without a runtime adapter, and farmd never
  pulls. If operators keep provisioning images, the module and its plan go
  together.
- Print-only unit templates aren't reboot survival. A real reboot through
  the runbook is the proof.

## Evidence stays, status gets fixed

Measurement reports and dated designs explain why a threshold is what it
is, so they stay. What changes is status where the code moved: the job-farm
prototype and scheduler-trait plans need a line saying what landed, and the
local-ci-hub phase-1 design wants archiving with a redirect once its
references are checked. Every `scripts/check_*.py` is referenced by the
validation graph or the Makefile, and each farmd demo proves a different
shape, so none of those is dead.

## Owner calls that still block wiring

Cache credit and the pool aren't among them any more. The owner settled
both on 2026-12-16: warm runs earn the same CI credit as hermetic ones
with their assumptions in the receipt, and cooperation is assumed, so
HTCondor schedules the live network with two worker tiers split by data
sensitivity. The replan beside this note governs the second call. What
remains open is narrower, and none of it blocks the cache or pool wiring.

1. Is a trusted-LAN tier wanted with presence disclosure included, and
   which presence tier is the default?
2. Who owns an internal object-store bucket, its budget, and its data
   classification?
3. Which tray dependency serves Linux, and does Windows get WSL2 or a
   native worker?
4. Does farmd ever pull images, or does the pool's image seeding stay
   an operator step with cached digests advertised for Rank?
