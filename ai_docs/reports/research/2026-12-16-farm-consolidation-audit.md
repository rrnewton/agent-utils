Consolidation audit: farm, dagrun, store, and mesh — 2026-12-16

BOTTOM LINE

The live code is mostly one system; the unwired contracts are where the
generations are piling up. Farmd's reference and HTCondor backends already
answer one trait, the dashboard already wraps one health snapshot, and
agent-teams already owns message custody. Against that, three different
bulk-store shapes, a job manifest that nothing constructs, an image GC with
no runtime adapter, and a tray adapter trait with no adapter all describe
work that later slices could easily build a second time. The fix isn't a
big deletion today. It's naming one owner per contract now, then deleting
each loser in the same slice that proves its replacement.

The one real collision that needs settling before anyone wires anything is
bulk bytes. `rs/farmd/src/host_store.rs` defines a whole-object SHA-256
plugin (`farmd/host-store-plugin/v1`), `rs/local-ci-hub/src/transfer.rs`
defines `store-transfer-manifest/v1` with BLAKE3 chunks and classified
routes, `rs/farmd/src/manifest.rs:1155` imagines a third
`farmd/artifact-manifest/v1` that exists nowhere else, and the LAN CAS
design proposes a local chunk store beside all three. Keep the transfer
manifest, move it to a shared library crate before the first connector,
and retire the farmd plugin wire when that connector carries a large
output. Farmd keeps only what farmd alone knows: which fenced attempt may
upload or read which declared output.

I didn't delete code in this slice. A broad gate was running on the next60
assembly throughout, #410 lane 2 timing was still running on a farm worker with no
results under its pre-registration, and the BLAKE3 lane owns the hashing
call that any store deletion would touch. The reviewable slice is the
owner map in the tree, with retirement gates, plus one stale claim fixed.

BASIS

- Origin main `ecc6c3cbd`, which already carries #3114
  distributed-dag-partitioning (typed attempt timings, adapter bundles,
  `measured_bytes`). The coordinator inventory was written against
  `73d765b26`; lane 1 of #411 has landed since.
- In-flight assembly `vt-server/next60` at `a4b0ffe21`: #3119
  store-transfer-routes, #3115 mesh-relay-auth, #3116 farmd-static-binary,
  #3117 farmd-client-core (shared types), #3120 farmd-cgroup-mount, and
  the farmd skill. I read that tree through git and didn't touch its
  worktree, because its gate was running.
- `vt-server/runtime` at `587e463c1` for the exec-tmp farmd work, plus the
  scratch reports for #410 lanes 1 and 2, the partitioner, LAN CAS, mesh
  presence, #413 static and Windows, and the dashboard.
- No builds, no gate, no live farm, no host contacted.

ONE OWNER PER CONTRACT

- Live job record: `SubmitBody`/`Job`/`Attempt` in `rs/farmd/src/lib.rs`.
- Computation identity: `rs/farmd/src/manifest.rs`, unwired, derived from
  the live records when it's wired. It never becomes a second job record.
- Graph and artifact declaration: dagrun's model in
  `rs/dagrun-model/src/model.rs` with its Python edition. Bundle contents
  and identity stay with `py/tests/artifact_bundle.py`.
- Bulk bytes: `store-transfer-manifest/v1` and its routes, today in
  `rs/local-ci-hub/src/transfer.rs`, moving whole to a shared crate.
  The local CAS, the LAN pull, and the internal and external connectors
  all land there.
- Upload authorization: `rs/farmd/src/quarantine.rs`. No store, route, or
  daemon re-decides trust.
- CI evidence and receipts: `rs/local-ci-hub/`, including the frozen
  `ci-hub-store-wire/v1` in `rs/local-ci-hub/src/store.rs`. Farmd annotates
  that ledger; it doesn't grow one.
- Compiler cache: kache, one store per filesystem, with wrkslots owning
  slot custody and farmd owning only its claim-time refusal.
- Scheduling across hosts: the `Scheduler` trait in
  `rs/farmd/src/scheduler.rs`. Placement inside one graph stays dagrun's.
- Messages, hub custody, and presence: `rs/agent-teams/`. Bulk bytes never
  ride a message.
- Display: `rs/farmd/src/health.rs` decides, `dashboard.rs` renders,
  `tray.rs` derives the tray state from the same snapshot.
- Static distribution: `.github/workflows/farmd-static.yml`, one recipe.
- Reminders: `rs/tick-hub/`. It isn't a hub in either other sense, and the
  shared word shouldn't invite it to become one.

1. JOB MANIFEST, LIVE JOB, AND DAGRUN ARTIFACTS

What's real. A live job names a profile, a class, resources, an optional
git bundle, and output paths as plain strings (`SubmitBody`,
`rs/farmd/src/lib.rs:295`). Attempts carry typed timings and peaks since
#3114. Dagrun steps declare `publishes` (name, advisory path,
`measured_bytes`), `artifact_deps`, and `write_domains` in both editions,
and three adapter producers now export executable-only bundles whose
version-2 manifest carries the adapter cache key, sizes, and hashes
(`py/tests/artifact_bundle.py`, `py/tests/adapter_cache.py`).

What's unwired. Nothing outside tests constructs a `ProfileManifest`, a
`JobManifest`, or a `ResultManifest`. The only production callers of
`manifest.rs` are `OutputDecl` in quarantine and HTCondor, and the cache
functions reachable from `host_store.rs`, which itself has no caller.
HTCondor synthesizes every declaration as `large: false`
(`rs/farmd/src/htcondor.rs:1064`), because the live record can't say
otherwise. `ProfileManifest` also restates `Profile` and `Executor` field
by field with no constructor from either, so each new executor knob bumps
an unwired schema by hand: v6 and sandbox 9 on next60, v7 and sandbox 10
already on the runtime branch.

Keep the manifest, but stop paying for it twice. Its action key, result
identity, and credit rules are the right shape and nothing else in the
tree has them. The wiring slice should derive it rather than populate it
beside the live types:

- Build `ProfileManifest` from `shared::Profile` plus the resolved image
  digest, platform, and environment, on the worker. Advertise only the
  fingerprint, by adding it to `ProfileAd`; argv still never travels.
- Derive `JobManifest` from `SubmitBody` and that fingerprint. Scheduling
  fields (class, exclusivity, attempts, label) stay out of the key, as the
  module already argues.
- Widen live outputs from `Vec<String>` to declarations once, in the wire
  slice that first needs `large`, with old records reading as inline and
  not required. Don't add a parallel outputs field.
- Treat a dagrun bundle as content input, not as a new job kind. The
  bundle manifest stays the identity of what's inside; the transfer
  manifest names its bytes in transit; `InputRef` keys the content hash.
  Dagrun's `measured_bytes` is a planning hint and must never become a
  quota or a hash substitute.
- Jobs still name profiles, never commands. A partitioner that splits a
  graph therefore emits jobs against profiles an operator configured, or
  it stays offline. Adding a command field to farmd to make partitioning
  easier would trade the farm's whole trust story for convenience.

Delete `farmd/artifact-manifest/v1` as a name. `StorageRef::manifest_sha256`
should mean the transfer manifest's digest, and the comment should say so
in the store slice. `InputRef`'s `/inputs/` content mounts and the
`buck-re` gateway payload stay frozen: no new fields until a named
consumer exists, and if the manifest wiring slice arrives without a Buck
spike, the gateway payload goes and only the credit distinction stays.

2. HOST STORE, TRANSFER, CAS, AND THE LIVE BLOB TREES

Four stores hold or claim bulk bytes, and only two of them run.

- Reference coordinator blobs (`state/blobs/<sha256>`,
  `rs/farmd/src/server.rs`) carry input bundles and artifacts under caps,
  with have/want scoped to the submitter. Live custody.
- HTCondor coordinator objects (`cas/objects/<sha256>` plus
  `cas/manifests/`, `rs/farmd/src/htcondor.rs:1186`) hold whole promoted
  outputs. Live custody, despite the name it isn't a chunked CAS.
- `host_store.rs` (738 lines) is a checked plugin boundary with no caller,
  no shipped plugin, whole objects, and sequential SHA-256. Its
  authorization wrappers are the valuable half.
- `transfer.rs` (2,276 lines) is pure policy with no connector:
  classification before availability, closed FastCDC profile, opaque
  approval reference, receiver dials. The LAN design's slice 0 is already
  done on next60; only its placement half isn't.

Beside those, `rs/local-ci-hub/src/store.rs` runs the frozen ledger wire,
the worker bundle cache holds `state_dir/bundles/<sha256>` under quota,
and the adapter cache keeps executables by input key. Those three aren't
duplicates. The ledger wire appends events and fetches bounded evidence,
the bundle cache is one worker's evictable scratch, and the adapter cache
answers "have we built these inputs" on one host. None should grow upload,
chunking, or a second index.

Migration, in order:

1. Move `transfer.rs` whole into a shared library crate before the first
   connector, as the LAN design's slice 0 asks. Farmd shouldn't depend on
   the CI hub to move a bundle, and the hub shouldn't gain keys, grants,
   and a listener. Update callers in the same commit; there are none yet,
   which is exactly why the move is cheap now. Coordinate the hash
   vocabulary with the BLAKE3 lane rather than settling it twice.
2. Build the local CAS there: parallel BLAKE3, verified commit order,
   inventory, materialization, explicit prune. Share the durable-write
   helper with `rs/local-ci-hub/src/publish.rs` instead of writing a
   second opinion about fsync.
3. Add connectors behind `select_route`: internal object store through a
   downstream subprocess, direct LAN pull under a scoped grant, external
   staging for approved content. The subprocess shape comes from
   `host_store.rs` and the hub's wire discipline — hello and limits,
   paths and digests rather than bytes in JSON, refusals apart from
   results — but the contract is new and versioned, because neither
   existing wire can upload chunks.
4. In the slice where a large farmd output first moves that way, delete
   `CommandStore`, `HostStoreManifest`, `StoreObject`, the four
   `farmd/host-*` schemas, and `run_plugin` from `host_store.rs`, along
   with their tests. Fold `UploadManifest` and `AuthorisedRead` into
   `quarantine.rs` as the farm's authorization to use the shared store,
   and delete the file. Nothing outside the crate can be using the plugin
   wire, since no claim, report, collect, or CLI path reaches it.
5. Converge the live trees last, and only by reading both. New writes go
   to the CAS, `blobs/` and `cas/objects/` stay readable for a stated
   period, an explicit dry-run command migrates, and an issue with a due
   date removes the old readers. Cited evidence keeps a durable copy;
   expiry must never quietly shorten a receipt.

Trust doesn't move during any of this. Untrusted attempts still get one
quarantined upload per generation and no store credential, no dedup, and
no presence question. A LAN grant names one manifest for one enrolled
receiver, so there's no fetch-by-hash for anyone to probe. Internal-only
content reaches no external route however broken the internal ones are.

3. CACHED-DEV, KACHE, TARGETS, AND CHECKOUTS

Cached-dev isn't a second cache. It's an unwired run mode in
`manifest.rs:275` that requires both a kache store and a persistent target
root, pins the three kache switches off, and caps credit at
`ResultCredit::DevOnly`. Wrkslots already runs the real custody: per-slot
build cache roots and shared-store discovery in `py/wrkslots/cli.py` and
`py/wrkslots/sandbox.py`, mirrored in `rs/wrkslotsd/src/sandbox_state.rs`,
with a doctor that proves store identity without spawning a daemon. Farmd
should reuse those rules and that store, never mint a farm-only one.

The evidence so far doesn't support the mode as written. Lane 1 measured
a warm store at 0.48s against 19.32s plain with 55 of 55 rustc hits and
47 of 47 hashes matching, while the persistent target bought 78ms on top
and a one-file change saved only 11%. Its own verdict was kache alone at
that size. Lane 2 is measuring the minutes-scale commit mix, persistent
target beside kache, and reflinked checkout snapshots; its results don't
exist yet, so I haven't guessed them.

So: keep one kache store per filesystem under wrkslots custody, and make
cached-dev earn each half separately.

- If lane 2 doesn't clear the target rule, `RunMode` drops the required
  target root in the same slice that wires kache. Wiring locking,
  retention, and eviction for a root the numbers didn't earn would be the
  duplicate-prototype mistake in its purest form.
- A reflinked checkout snapshot, if it wins, belongs with the bundle cache
  in `rs/farmd/src/worker.rs`, because both answer setup cost. It isn't a
  compiler cache and shouldn't share retention or credit rules with one.
- The btrfs worktrees image (`py/wrkslots/worktreesimage.py`) holds slots,
  not build output, and the adapter cache holds executables by input key.
  Neither becomes a shared target tree. CoW dedup that kache already gets
  from reflinks isn't a reason to build a farm image beside it.
- Credit stays the owner's call, and it's still open: a warm run earns no
  CI or ledger credit in code today. Cache wiring shouldn't smuggle an
  answer in through a default.

4. REFERENCE, HTCONDOR, DONORS, AND THE PARTITIONER

Keep both farmd backends, because they aren't alternatives. The reference
backend is the executable specification and the fallback with no external
system; HTCondor brings CCB, IDTOKENS, and matchmaking the reference
should never grow. `scheduler.rs` already states the line well, and review
should hold it: a capability only one backend has is expressed in the
shared records or it doesn't ship.

What that means for #410 specifically:

- Priority and affinity get one vocabulary in the job record first, then
  each backend translates it. Class credits with aged protection
  (`rs/farmd/src/server.rs:1223`) and HTCondor job priority are already two
  spellings of one idea; a third, backend-only Rank knob would make the
  CLI lie about which backend you have.
- Warm affinity waits on its gates. Collector identity is self-asserted,
  so a warm claim is unauthenticated, caches are trusted-only while
  HTCondor execute boxes are the untrusted tier, and no intended-network
  run exists. A trusted HTCondor pool tier is an owner decision, not a
  Rank expression.
- Preemption doesn't exist on either side, and start-only ordering should
  come before any eviction. The demo's `PREEMPT = False` is honest.

Merge-queue donors (`rs/merge-queue/src/donor.rs`) are the third lease
system, and they're live: claim, renew, bundle, report over a command
route, with exact-commit receipts. They aren't farmd jobs, because the
queue owns candidate state, tool identity, and landing. But donors are
where a shared store earns its keep first, since bundles reach 256 MiB
over that route, and they're the proof that command routes carry real
work. Retire donor leases only if farmd ever carries validation with the
same receipt semantics and a shadow run agrees; don't merge the records
speculatively.

Admission has three domains for a reason, and a fourth would be a defect.
`scripts/gate.py` admits gates on a host, `rs/dagrun/src/admission.rs`
admits a run against memory, and `rs/farmd/src/governor.rs` decides what a
donated box gives. The farm decides placement and the box decides
admission; a partitioner reads those answers and doesn't re-decide them.

The partitioner itself extends dagrun's planners rather than starting
fresh. Greedy-LPT, critical-path, and CPA live in `rs/dagrun/src/estimates.rs`
with the Python edition beside them, and `common/docs/dagrun/PLANNER_DESIGN.md`
already carries HEFT and MCPA beside the measured bundles. The first
implementation should be offline and read-only, in one edition, pricing
edges from `measured_bytes` and farmd attempt timings, with one fused
local job always a candidate. Missing costs stay missing. If it becomes a
CLI verb, edition parity applies then; a research model doesn't need two
implementations to be wrong in.

5. AGENT-TEAMS, HUB, PRESENCE, AND THE MESH DAEMON

Agent-teams owns this, and #3115 made the gate real: exactly one relay hop,
bound to a key-authenticated peer, private bodies refused, link health
judged by age. Nothing produces a trace yet, so the next slice is a durable
spool and a pull verb under that same gate, not a daemon. Presence follows
pull and a unique node identity, in that order, because presence keyed by
a reusable host name lets two nodes overwrite each other.

Three transports already exist and a fourth needs numbers:

- Forced-command SSH from `ssh enroll`, with a dedicated key, strict host
  keys, and verbs limited to accept, receipt, fence, probe, and ping
  (`rs/agent-teams/src/route.rs`, `serve.rs`). This is the locked-agent
  answer #412 wants, for messages.
- Command routes, which merge-queue donors and team traffic both use to
  run a tool on a reachable host. The route is the authentication, and the
  spoke never has to be reachable.
- The farm's SSH stream-local tunnel template in `rs/farmd/src/cli.rs:916`,
  which carries a Unix socket to a worker. It's print-only, it assumes an
  unrestricted alias, and no unit has run as written on a second box.

That tunnel is the one to watch. It should either become a forced-command
route on the agent-teams pattern, with enrollment and a restricted key, or
stay clearly labelled as an operator's own SSH arrangement. What it
shouldn't do is grow supervision, discovery, and enrollment of its own
beside agent-teams.

For #412, the order the evidence supports is measure, then build only what
the numbers demand. SSH bulk transfer, command-spawn cost, poll latency,
and reboot behaviour come first. The LAN CAS design already assumes no
standing daemon — a listener for one grant, then exit — and it names the
conditions under which a daemon or mDNS would earn itself. Scoped remote
execution is a separate surface with per-peer allowlists and a durable
audit record; it shouldn't ride in on a transfer listener, and agentctl
federation shouldn't arrive as a side effect of either.

Identity deserves one explicit rule, because four systems mint keys.
Farmd pins a server key and then sends bearer tokens, which its own docs
say isn't channel binding. Agent-teams signs envelopes per team and host
and enrolls SSH keys per pair. HTCondor uses IDTOKENS. The transfer design
proposes one device key per machine, deliberately separate. Key separation
is right; four enrollment ceremonies aren't. Enrollment should be one
owner action that records a device and its boundary, with each system
holding its own key under that record.

Local-ci-hub and tick-hub don't compete here. The CI hub is an append-only
evidence ledger with receipts and verdicts; tick-hub is a cadenced reminder
engine with no hosts in it at all. Neither grows presence, a spool, or a
listener. Farm results reach the ledger through `run.annotate` and the
receipt path the hub already has.

6. DASHBOARD, TRAY, HEALTH, AND SHARED TYPES

This is the healthiest area in the audit. `health.rs` aggregates at the
source for both backends, `dashboard.rs` wraps one snapshot whole and adds
only local capacity and storage, and `tray.rs` derives colour, tooltip, and
menu from that same snapshot. #3117 moved `Profile`, `WorkerConfig`, and
the storage types into `shared.rs` so the client surfaces stop importing
the worker for a struct.

Two things still want attention:

- Health carries its own `Tray` with action ids (`refresh`, `view-queue`,
  `run-doctor`), while `tray.rs` builds a different menu (`open-dashboard`,
  `refresh`, `quit-tray`) and ignores the actions. Two vocabularies for
  what a tray may do will drift. The adapter slice should pick one: health
  keeps icon and summary, tray owns the menu, and `actions` either feeds
  that menu or leaves in a v2.
- `Adapter`, `Headless`, and `icon_rgba` in `tray.rs` are dead code with
  tests, waiting on a dependency decision for Linux and a port for
  Windows. They're small and they state their absence honestly, so I
  wouldn't delete them ahead of the owner's call. I also wouldn't let a
  second adapter shape appear beside them.

No client crate yet. `shared.rs` still reaches into executor and governor
types, so it isn't a boundary, and a Windows stub nobody can build would be
worse than nothing. The gate is a CI job that builds the client core on
Windows; until it's green, no tray adapter lands.

7. STATIC DISTRIBUTION AND INSTALLATION

One recipe exists and that's the right count. `.github/workflows/farmd-static.yml`
builds musl, proves static linking, runs help, and uploads the binary; it
hasn't run in CI yet, which #3116 says plainly. `rs/farmd/install.sh` is a
different job — a checkout build that names its commit and installs demos
and docs beside the binary — and `build-fuse2fs.sh` pins a dependency
farmd probes anyway. Keep all three, and don't add a release shell script
beside the workflow.

Signing, reproducibility, aarch64, and upgrade or rejoin are still missing,
and they belong in that workflow and its docs. The deployed-skew work in
#3125 matters more than another artifact: an old binary installed by hand
is the standing risk, not a missing download.

8. HANDROLLED AND PLACEHOLDER PATHS

Handrolled isn't the problem here; unproven is. The CLI, the HTTP server in
`dashboard.rs`, and the reference queue are all bounded, tested, and
deliberate about their ceilings, and each avoided a dependency the tree
hasn't chosen. I'd keep every one.

The placeholders worth naming, with what settles each:

- `oci-runner` refuses every job, because its limits aren't enforced
  (`rs/farmd/src/executor.rs:1856`). It costs a branch in each new executor
  knob. Keep the refusal, and delete the kind if no outer-cgroup slice is
  wanted; don't let it accumulate shape checks forever.
- Docker is a fake-CLI contract, unproven live, and egress through pasta is
  experimental in the same way. Both are labelled where an operator reads
  them. A live proof or a deletion should come before either gains a
  feature.
- `image_gc.rs` (861 lines) has policy, a proved cache filesystem, and no
  runtime adapter, pull path, or worker pass. Farmd never pulls, so nothing
  deletes an image today, and health reports `unwired`. It stays only while
  image distribution is wanted; if the answer is that operators provision
  images, the module and its plan go together, keeping `statvfs` where
  doctor storage uses it.
- `buck-re` and content inputs, as above: frozen until a consumer exists.
- Print-only unit templates aren't reboot survival. A real reboot through
  the runbook is the proof, and until then the docs should keep saying so.
- HTCondor's placeholder executable is not a placeholder in this sense. The
  wrapper ignores it by design so a job can't name a command.

9. PLANS, DOCS, AND SCRIPTS

Evidence stays. The measurement reports, the shadow comparison, and the
dated designs are how a later reader knows why a threshold is what it is,
and deleting them to look tidy would cost more than it saves.

What does need fixing is status. Several plans still describe the world
before their own work landed:

- `common/docs/farmd/OSS_HANDOFF.md` said HTCondor retries weren't product
  code. They have been since farmd 0.8.0, in `htcondor.rs` and
  `HTCONDOR.md`. This slice fixes that line, because a handoff doc that
  understates the code sends the next lane to rebuild it.
- `ai_docs/plans/2026-12-12-job-farm-prototype.md` still opens "design
  only", and the scheduler-trait plan says no HTCondor backend is built.
  Both are cited from code, so they need a status line pointing at what
  landed rather than a move.
- `ai_docs/plans/2026-10-30-local-ci-hub-design/DESIGN.md` says phase 1 with
  no code moved, beside a shipped hub in two editions. Its shadow and
  switch notes are evidence; the design wants archiving with a redirect
  once someone checks its eighteen references.
- The manifest, host-store, and image-GC plans are accurate about being
  unwired. Keep them, and let the owner map say which one loses.

Scripts are in better shape than the brief feared. Every `scripts/check_*.py`
is referenced by the validation graph or the Makefile, so none is dead, and
none should go without its node moving first. The farmd demos each prove a
different shape — host workers, one container, bundle dedup, a real
HTCondor pool — and `install.sh` ships them deliberately. They're demos,
not tests, and the docs already say what each one doesn't prove.

EXACT DELETION QUEUE

Nothing here is safe to delete blind today. Each line names the proof that
makes it safe, and the deletion belongs in that slice.

1. `farmd/artifact-manifest/v1` in `rs/farmd/src/manifest.rs:1155`, when
   `StorageRef` names the transfer manifest. A comment today, a schema
   collision later.
2. The plugin wire in `rs/farmd/src/host_store.rs` — `CommandStore`,
   `HostStoreManifest`, `StoreObject`, `run_plugin`, the four schemas, and
   `rs/farmd/tests/host_store.rs`'s plugin half — when a large output moves
   through the shared store. Authorization folds into `quarantine.rs` and
   the file goes.
3. `TargetCache`'s requirement in `RunMode::validate`, if #410 lane 2
   doesn't earn a persistent target beside kache.
4. `BuckReGateway` and `re-gateway`, if manifest wiring arrives without a
   Buck spike. `ResultCredit::RemoteExecution` stays.
5. `rs/farmd/src/image_gc.rs` and `rs/farmd/tests/image_gc.rs`, if operators
   keep provisioning images and farmd never pulls. `statvfs` moves to
   doctor storage first.
6. The `oci-runner` kind across `executor.rs`, `worker.rs`, and
   `doctor_storage.rs`, if no outer cgroup is coming.
7. Health's tray `actions`, or tray's separate menu, in the adapter slice.
   One vocabulary survives.
8. Reference `blobs/` and HTCondor `cas/objects/` readers, only after a
   migration command has run and a deprecation period has passed.
9. Donor leases in `rs/merge-queue/src/donor.rs`, only after farmd carries
   validation in shadow with agreeing receipts. I don't expect this soon.
10. Stale status lines in the plans above, which is the only item that's
    safe right now.

WHAT THIS SLICE DOES

One documentation commit on next60: `ai_docs/plans/2026-12-16-farm-mesh-consolidation.md`
carrying the owner map, the retirement gates, and the rule that no new mesh
daemon, CAS store, or cached-dev wiring lands without replacement proof,
plus the HTCondor retry correction in the OSS handoff. No code, no
evidence deleted, nothing live touched.

OWNER CALLS THAT STILL BLOCK WIRING

1. Does a warm-cache run earn CI and ledger credit, or is it a fast
   pre-check with a hermetic run owning the receipt?
2. Is a trusted HTCondor pool tier wanted, or does warm cross-host work
   stay on reference pull workers?
3. Is a trusted-LAN tier wanted with presence disclosure included, and
   which presence tier is the default?
4. Who owns an internal object-store bucket, its budget, and its data
   classification? Without an owner, the first transfer route is out and
   the LAN pull becomes the first connector.
5. Tray dependency on Linux, WSL2 against native on Windows, and code
   signing.
6. Does farmd ever pull images? That answer decides whether image GC is a
   contract or a deletion.

Unverified: I ran no builds or tests, so every claim about wiring comes
from reading callers in the next60 tree. #410 lane 2, the next60 gate, and
the BLAKE3 lane were all still running, and any of them can move a line
above.

## Owner design: one caching filesystem, transferred ownership

The owner settled the framing this audit left open. A generic central
caching filesystem holds directories owned by agents or wrkslots, and
ownership transfers to farmd for a job. Dual use through handoff is the
key, not separate caches per tool.

Kache is another instance of that shape. A long-lived coordinator owns the
kache directory, and any agent or farmd validate with its target on the
same filesystem gets faster. Detection stays opportunistic: configured
kache on the same filesystem, proved by doctor identity, means farmd uses
it; anything else means plain. Farmd shouldn't require both halves.

Old targets and optional kache are intentionally non-hermetic poke-holes.
Results record the mode and provenance explicitly, output equality gets
measured because correct cargo and kache should match, and credit policy
records non-hermetic mode as itself rather than refusing it unquestioned.
A hermetic receipt still matters where the receipt is the product, such as
release and acceptance evidence.

## Owner replan: HTCondor is the scheduler

Cooperation is assumed; adversarial lying isn't the current worry. The live
network design puts HTCondor server and clients in Podman containers, with
Condor owning network, queue, ranking and dispatch. Farmd keeps profiles,
the executor and records behind the one Scheduler trait. Warm cache state
feeds Rank, and data classification becomes Requirements enforced before
transfer, because two worker tiers differ by what private data they may
receive. The reference backend stays only as local fallback where that
earns its keep.

Migration keeps the live reference farm running. A Condor pool starts beside
it with disposable profiles, then one worker tier and one job class move at
a time, with records compared before the reference queue drains. Nothing
cuts over on a flag day.
