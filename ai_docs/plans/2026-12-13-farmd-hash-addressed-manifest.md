# farmd: canonical hash-addressed manifests, cache, and verification replicas

Design for #3008 job-farm-prototype, 2026-12-13. The pure contract lands
with this note as `rs/farmd/src/manifest.rs` (encoding, validation,
cache-hit and quorum decisions, focused tests); scheduling, records, and
the store are later slices below. Large outputs follow the chunked-CAS
design studied separately (coordinator mints scoped grants, manifest hash
plus sizes in the record, mark-sweep GC), with the owner-decided boundary
in [2026-12-13-farmd-scheduler-trait-quarantine.md](2026-12-13-farmd-scheduler-trait-quarantine.md):
trusted workers and collectors move chunks directly, untrusted workers
get one quota-bounded upload capability per attempt into quarantine
(presigned or coordinator-streamed) and never write the CAS. This note says how identity meets that store, and does
not restate it. Scheduling likewise sits behind that note's one trait —
the hand-rolled farm only as the dumb reference backend, HTCondor
answering the same CLI — so manifests, cache, and quorum are shared
semantics above the trait, never reference-server features.

## The problem in the current code

A job record names a profile, and a profile name identifies nothing
across machines: argv, image, and executor are worker-local configuration
(`worker.rs` `Profile`), the advertisement deliberately never carries
argv (`lib.rs` `ProfileAd`), and two workers can configure `build`
differently. So today there is no honest answer to "have we run this
before?" — the submit body hash is an idempotency check for one submitter
(server.rs), keyed on label and key and class, and blind to what would
actually execute. Any cache built on name plus commit would serve one
machine's toolchain as another's.

Three further facts shape the design. The checkout keeps `.git`
(`prepare` clones the bundle and detaches), so history depth and extra
refs are observable inputs. Host jobs inherit the worker's environment
and paths, and container jobs get only the thread-cap environment their
millicores derive, no profile environment, hostname, or uid pinning
beyond the runtime's user mapping — what a job can observe is wider than
what the record says. Network modes, fractional CPU, and the foreground
governor have landed, so the manifest takes the executor's `NETWORKS`
(`none|egress|host`; egress is pinned podman/pasta only, and a
docker+egress manifest refuses by the executor's name) and the same
millicores rather than duplicating either. The governor adds no manifest
field: governed workers run host profiles only until container cgroup
nesting is proven, and host profiles have no manifest, so no profile is
both governed and manifest-bearing today.

## Three records, three hashes

**Profile manifest** (`farmd/profile-manifest/v2`), built and kept on the
worker: sandbox recipe version (`SANDBOX_VERSION` 2 exactly), executor
(`podman|docker`), resolved
platform, image digest (64 hex; no name, no tag, and for a multi-arch
index the resolved per-platform manifest — an index digest does not say
which image ran), argv with container placeholders expanded, the explicit
environment farmd sets, network mode, pids limit, explicit allowlisted
devices, capabilities (empty today), and seccomp (`runtime-default`
today), all encoded unconditionally so a device profile fingerprints
apart and every default changed once (#3066 farmd-device-profiles;
nothing was wired to a cache when it bumped, and device cacheability —
kernel, KVM, and CPU features are undeclared — must be settled before
cache wiring caches a device job), and run mode with its
worker-only payload (below). Only its SHA-256
**fingerprint** is advertised. That preserves "never its argv" while
making profile identity comparable: the coordinator can tell two `build`
profiles apart without learning either. Host profiles have no manifest at
all — no image, ambient environment and toolchain — so they never cache
and never run a verification replica. `{job_id}` in argv refuses a
manifest: a per-job value declares a per-job result.

**Job manifest** (`farmd/job-manifest/v2, with a closed hashed executor term`), coordinator-side, whose hash
is the action key: profile fingerprint, network mode and run-mode kind
repeated (so a hit or credit can be refused without seeing the profile;
the worker checks agreement before running), requirement labels, inputs,
resources, timeout,
declared outputs. Inputs are content hashes at disjoint mounts:
`git-bundle` keys bundle bytes *and* commit and tree, because `.git` is
observable — two bundles of one tree meet only after materialisation
learns to strip them to a canonical checkout, which is a slice of its
own with its own sandbox-version bump. `content` inputs key the content
hash and size, never a chunk-manifest hash. Resources are what a job can
observe — millicores, memory, disk, plus timeout — while exclusivity,
class, attempts, submitter, label, idempotency key, and timestamps name
a request or its scheduling and stay out. Requirement labels stay in,
conservatively: a label may select a CPU feature the platform string
does not name. Output declarations key path, required, large-or-inline,
and ceiling; retention does not, because how long bytes are kept cannot
change what they are.

**Result manifest** (`farmd/result-manifest/v1`): exit code and output
content — path, SHA-256, bytes, executable bit — plus missing declared
paths. Exited runs only. A timeout, OOM kill, cancellation, setup or
store failure, or lost lease is a non-vote, never a result: it says what
the box was doing. The log is evidence beside the entry, not in the hash,
because honest replicas' logs differ in timings and pids. Storage shape
is likewise unhashed: one content re-chunked at another size, or moved
between inline blob and CAS, is one result. The executable bit is in,
because the inline artifact record drops mode today and a cache returning
a non-executable binary is a wrong result.

### Canonical serialization

Hashes are over a length-prefixed binary encoding, never JSON: field
order, string escaping, and number spelling are serializer choices, and a
cache key must not change when a serializer does. Records may be stored
as JSON (unknown fields refused, so a new field cannot be silently
unkeyed); they are validated, then re-encoded to be hashed.

The encoding is the schema string, a NUL, then fields in declaration
order as the `manifest.rs` methods write them. Integers are big-endian
fixed width (u64, i64 for the exit code), a boolean one byte, a string or
byte string a u64 length then the bytes (UTF-8 as given, no
normalisation), a SHA-256 its 32 raw bytes, a git id its raw bytes
length-prefixed (20 or 32), a list a u64 count then its items, an option
0 or 1 then the value. Sets — environment, labels, inputs, outputs,
missing — are sorted by key before encoding and duplicates refuse; argv
order is meaning and is kept. There are no floats anywhere; CPU is
millicores. Length prefixes make boundaries unambiguous (`["ab","c"]`
is not `["a","bc"]`), which the tests pin, along with golden vectors
produced by an independent Python implementation of this paragraph, so
the format is pinned by two encoders rather than ratified by one.

Changing any of this after it lands is a v2 schema with a new domain,
never an edit to v1: old entries then miss cleanly instead of colliding.
Run modes were folded into v1 before that, while nothing was stored or
wired, and the golden vectors were re-derived by the independent encoder
(verified first against the pre-mode vectors) rather than copied from
the Rust output. A mode encodes as its kind, then each payload as an
option in declaration order — kache id, mount, daemon unit; target mount
and ceiling; gateway id, destinations sorted, CA digest raw.

## Run modes: hermetic, cached, buck-re

Owner-decided modes, typed in `manifest.rs` (`RunMode`, `KacheStore`,
`TargetCache`, `BuckReGateway`, `ResultCredit`, `CacheReceipt`) and,
like the rest of this contract, not yet wired into a worker
configuration. The cached mode was `cached-dev` in this note's first
version, with both halves required and its results capped at developer
credit. The owner settled the opposite on 2026-12-16, and the paragraphs
below say what the code does now. What has
landed under it is exact: the executor's `none|egress|host` (egress
pinned podman/pasta only, refused for docker in the manifest too),
millicore quota with per-job thread-cap environment (a profile may not
pin those keys), and the opt-in cpuset. What has not: cache mounts or
profile environment, a `re-gateway` network (`NETWORKS` has no such
value), and any governed container — the governor is host-only, so no
mode is governor-wired. No worker configuration may claim a
non-hermetic mode until its wiring slice implements it. The
detailed payload stays on the worker inside the profile fingerprint; the
job manifest repeats only the kind. A submitter still names only a
profile — never a store, a target, a destination, or a mode of its own.

| Mode | Network | Shared state | Credit |
|---|---|---|---|
| `hermetic` | `none/egress/host` | none | reproducible only on `none` |
| `cached` | `none` | kache store, target, or both | full CI credit with a receipt |
| `buck-re` | `re-gateway` | RE's own cache | remote execution |

**A warm run counts, and its receipt says what it assumed.** Ordinary
CI credit and reproducibility turned out to be two questions that this
note first collapsed into one. `earns_full_ci_credit` counts a warm
kache or cargo run exactly as it counts a hermetic one, because correct
cargo and kache produce the plain run's outputs and the machines sharing
a store are cooperating. `credit()` still names the evidence
`NonHermeticCached`, since cache contents are mutable inputs and hashing
a store's name pins nothing in it. A warm result therefore gets no farm
action-cache entry and no verification quorum, however many replicas
agree through one store: `cache_hit` and `assess_quorum` refuse by name
(`cache-cached`, `quorum-not-reproducible`) rather than trusting callers
to check. Hermetic runs stay available for those claims, for release
receipts, and for a consumer that explicitly demands a clean run.
Ordinary validation isn't required to pay for one.

The receipt isn't optional. `CacheReceipt` (`farmd/cache-receipt/v1`)
rides in the attempt and ledger row, never in `ResultManifest`, and a
cached run without a valid one refuses credit by name. It records the
actual holes, target provenance and ownership under its lease, the
logical kache store with the doctor's identity basis or the closed
reason kache didn't run, cargo, kache, and rustc versions, and the flags
and allowlisted environment that mattered. The environment is an exact
allowlist rather than a prefix rule, because `CARGO_REGISTRY_TOKEN`
shouldn't reach a row that gets copied — and values are judged too, since
names alone would carry that token under `RUSTFLAGS` and a host path under
`CC`. Versions, the target triple, switches, the epoch, and the C compilers
have shapes that can't hold either; flags and flag-like environment remain
free text and refuse secret-shaped names, URLs, home expansions, and absolute
paths outside the container's own roots. A bare word can still be anything,
so the promise stops at catching an accidental leak, with the real boundary
being that wiring builds the receipt from the worker's profile and the
environment it set rather than from anything a job supplied. Both halves of
the check run the receipt's own consistency, because the worker's half is
the one before the row leaves the box. Equality with a plain run stays a
measurement — shadow comparisons against plain controls — rather than
something the receipt asserts.

Its kache rules are the settled shared-store rules of #2946
slot-build-cache-roots, checked against the profile environment rather
than trusted to agree: `RUSTC_WRAPPER` is an absolute image path ending
`/kache` under `/usr`, `/opt`, `/bin`, or `/sbin` (never a PATH lookup, a
binary an earlier job planted, or a host home the receipt would then copy,
so the wrapper is pinned too), `KACHE_RUSTC_PATH_NORMALIZE=0`,
`KACHE_CC_PATH_NORMALIZE=0`, and `KACHE_BUILD_SCRIPT_CACHE=0` — no path
normalisation answering for a path the job did not run at, no cached
build script executing out of a mutable store — `KACHE_CACHE_DIR`,
`KACHE_CONFIG`, and `KACHE_RUNTIME_DIR` derived from the mount, never
kache's default store, and no unmodelled `KACHE_*` switch. A hermetic
or buck-re profile setting a wrapper or `KACHE_*` refuses too
(`mode-ambient-cache`): a compiler cache is said out loud. Cargo's other
spellings for the compiler, its wrappers, and the target directory —
`RUSTC`, `RUSTC_WORKSPACE_WRAPPER`, `RUSTDOC`, and the `CARGO_BUILD_*`
forms of each, `CARGO_BUILD_TARGET_DIR` included — refuse in every profile
(`mode-unmodelled-cargo-env`), since each one could wrap crates or move the
target while the mode and the receipt said otherwise, and the receipt
couldn't record the key even if it wanted to. The compiler is the pinned
image's own, so several toolchains in one image would need a modelled
field, and a compiler cache through `CC` or `CXX` refuses on the same
terms. Wiring drops every inherited `RUSTC_WRAPPER`, `KACHE_*`, unmodelled
cargo spelling, and `CC`/`CXX` before setting exactly the manifest
environment, because the worker's own shell is where a stray workspace
wrapper comes from and checking the profile alone wouldn't catch it. The
store is the daemon's custody, never farmd's:
one logical store per filesystem (the host path is worker configuration,
subject to #2946's ancestor refusals, and never travels or hashes), its
custody unit created and owned outside farmd, farmd never starting,
creating, pruning, or repairing it. Detection is opportunistic, since
the profile only gives permission. The worker uses kache when the
doctor's identity proof shows the unit serving that store on the same
filesystem as the target, runs plain with a named reason when the store
is absent, inactive, or differently placed, and refuses contradictory
custody by name rather than hiding broken setup behind a slow build. A
wrapped target whose store is down means a fresh plain target, because
building plain over the old one is the silent stale answer cargo can't
detect. Whether the daemon's runtime socket works across the container
mount under the runtime's uid mapping is a wiring-spike proof, not an
assumption here.

The target lives on the host's central caching filesystem, under one
owner at a time, and it never travels without its checkout. The #410
farm-ci-local-cross-host measurement settled that much: a retained
target under a fresh clone ran at about 97% of plain, because every
source was newer than the target, while the same target beside a
checkout whose mtimes survived ran the real commits in about half the
wall time. The receipt therefore refuses a retained target under a cold
clone, and it carries the pair's story beside the lease — repository,
checkout shape, empty or retained target, the commit proved, and the
commit before it. `checkout_target_lease` is the tested core: farmd's
own pairs keyed by profile fingerprint, submitter, and repository, reuse
in place for the ordinary job, reflinked reserves made from idle pairs
for concurrent ones, and quarantine rather than reuse for anything a
crash or a dirty tree left behind. Its design note,
`2026-12-16-farmd-checkout-target-lease.md`, records the trap the
measurement found the hard way — `checkout -f` after a reflink rewrites
every file — and sequences the wiring, which still hasn't happened.
Slot and agent imports come last there, since a target built at host
paths wouldn't match the container mounts cargo fingerprinted.
`max_bytes` is required and enforced between attempts by discarding the
target whole, since cargo targets don't trim safely artifact by
artifact, and admission counts the resident pairs the lease inventory
names. Kache and target mounts
are disjoint under `/cache/`, and job inputs mount only at `/checkout`
or under `/inputs/` in every mode, so submitter content shadows no
store, system tree, or output root; declared outputs may not name a
file and its own child either.

**Buck-re gets a gateway, not a network.** `re-gateway` is a fourth
network value only this mode may name, and it is not egress with a nicer
name: the container gets no default route, no DNS, and no credential,
only a worker-administered gateway (a socket, or a veth to a farmd
proxy) that resolves names itself, dials exactly the profile's 1..=8
exact `host:port` destinations — action, CAS, and materialisation where
they differ; no scheme, path, userinfo, or wildcard, because a pattern
is an egress policy and a list is a gateway — and authenticates them
against the pinned CA digest. There is no CONNECT, no other SNI, and
nothing a submitter can widen, since destinations exist only on the
worker. No local kache or target beside it, and buck-out stays in the
attempt work directory: RE's content-addressed cache is the cache, and
farmd never caches the answer again (`cache-buck-re`). Credit is
`RemoteExecution`, deliberately neither reproducible nor worthless —
farmd cannot yet see RE action or platform digests, and recording those
is what could promote it, in a new decision. The full-CI-credit question
therefore refuses buck-re by name (`full-ci-credit-buck-re`) rather than
answering false, which every boolean caller would read as "doesn't count".
Two wiring proofs gate this mode, and it does not ship on the type alone: that Buck's RE client
works through a re-originating gateway at all, and that credentials can
stay outside the container (gateway-held, or a scoped per-job capability
if the protocol forces end-to-end auth — never the worker's standing
credential in a job, and trusted submitters until that is scoped, since
RE access is itself a capability a job can spend).

## Cache: network-off, per-submitter, proof topped up

Only hermetic `network: none` may be cached or served. With egress or
host networking the real inputs include whatever answered, undeclared,
and no hash of the declared part fixes that; `cached` is `none` and its
contents still aren't pinned, for the reasons above. Cacheability is also opt-in per
profile (a `deterministic` administrator assertion, wiring slice): the
manifest proves the inputs are pinned, not that the program ignores the
clock, and only the profile's owner can assert the second.

The index is (submitter, action key). A cross-submitter hit would serve
outputs to someone who merely knows input hashes, and hash knowledge is
not possession — the CAS dedups physically underneath, the index is the
boundary. Entries record result, result hash (recomputed on every hit),
agreeing-replica evidence, one agreeing replica's log (labelled as such
when served), and expiry following the outputs' CAS retention. A hit
checks, each refusal named: network off, action match, submitter, expiry,
result hash, failure policy, and that the entry's evidence meets the
*request's* quorum — policy is never in the action key, so a stricter
request tops verification up with more replicas instead of starting over
or, worse, assuming. Presence of inline blobs and CAS manifests is
checked by the caller before serving; an entry whose chunks were swept
misses at lookup, not at collect. GC treats live entries as roots beside
job records, under the same signed-snapshot, grace-aged mark-sweep as
large artifacts; expiry and a size ceiling bound the index itself.

Failures are stored but served only when the policy asks, and that
requires quorum at least 2: one flaky run must not poison a commit.
Success on one replica is the cheap default; what that risks is stated
below, not hidden.

Lookup happens at claim time in v1, not submit time. Until a worker is
chosen the profile fingerprint may not be unique — same name, two
architectures — and picking whichever fingerprint happens to be cached
would let cache contents choose the architecture. At claim, the
fingerprint is known, the key is exact, and a hit completes the job
without a lease to run anything. A submit-time fast path is sound only
when candidate fingerprints are a singleton, and can come later if poll
latency ever matters.

## N replicas and quorum: determinism, not Byzantium

Policy is a replica budget N (distinct workers), a quorum Q of agreeing
completed replicas, optional one-vote-per-asserted-host, and the failure
rule above. Non-votes spend budget without voting, which is why Q may be
below N. A completed dissent is never outvoted: workers here are trusted,
so disagreement means the computation is nondeterministic or a worker or
store is corrupt, and 2-of-3 agreement from a nondeterministic job is a
coin that came up heads twice. Conflict therefore caches nothing, records
the digests, answers the job from one named replica loudly, and writes a
tombstone for the action key — otherwise a flaky job re-caches on its next
single-replica run and the conflict was learned for nothing. The tombstone
dies naturally when profile, sandbox, or inputs change the key; an
administrator can clear it by name. Untrusted capacity is a different
problem (signed results, a real majority rule, Sybil resistance) and must
not reuse this decision function; upload quarantine (the trait note
above) proves only that the bytes received are the bytes claimed, never
that they were computed honestly.

Replicas pin the profile fingerprint of the first claim, exclude workers
that already voted or non-voted, and are not the current attempt model:
today a success is terminal and only could-not-run or a lost lease
retries. Wiring needs replica records beside the job (or child jobs with
a parent and a pinned fingerprint), each fenced as attempts are now, with
the job terminal when quorum verifies, conflict is named, or budget is
exhausted — exhausted without dissent answers from an agreeing replica if
one exists (uncached, reason named), and is could-not-run if none
completed. Execution replicas are not storage replicas: the CAS in the
large-output design is one store, and N runs do not make its disk
redundant. If artifacts become a record rather than a cache, chunk
replication is that decision, separately.

Cost is the owner's dial, so the defaults should be cheap and the audit
real: Q=1 for ordinary deterministic profiles, Q>=2 where a wrong cached
result is expensive, and sampled re-verification of live entries (run one
more replica of a random entry, tombstone on dissent) so single-replica
entries earn or lose trust over time instead of being believed forever.

## What the hash does not prove

Pinned inputs are not determinism. A cacheable profile can still read the
clock, randomness, kernel version, CPU features beyond the platform and
labels, address layout, filesystem iteration order, and checkout mtimes
(currently clone time). Before any profile may claim `deterministic`, the
sandbox recipe (its version 1) must fix what farmd controls: hostname,
uid/gid in the container, explicit environment (there is no profile
environment field today; the manifest's env is what the recipe sets, and
adding profile env is wiring), umask, checkout mtimes normalised to a
fixed value, and CPU width. The landed thread-cap environment derives
from the keyed millicores, but without the opt-in cpuset affinity still
reports the host, and this v1 has no cpuset field: wiring must settle
that before anything is stored — cpuset required by the recipe, or the
field added while v1 is still unstored — never a fingerprint two
differently-pinned profiles share. The clock and randomness are not faked — that breaks more
programs than it fixes — they are the profile assertion's and quorum's
problem. Runtime version is deliberately not keyed; the sandbox version
is bumped when a recipe or runtime change is known to alter what a job
observes, and sampled re-verification is the net for the changes nobody
noticed.

Two oracles remain, named. A profile fingerprint is a hash of argv and
environment, so a secret in either is guessable offline; profiles must
not carry secrets, which is already the rule for records and logs. And a
cache hit is fast, so timing reveals that this submitter ran this before;
per-submitter indexing keeps that to the submitter's own history.

## Slices

1. This contract: manifests, canonical encoding, quorum and hit
   decisions, tests. No scheduling change.
2. Sandbox recipe v1 and profile fingerprints: fixed hostname/uid/env/
   umask/mtimes for `deterministic` profiles, image resolution by inspect
   (never pull), fingerprint plus deterministic flag in the advertisement,
   worker-side agreement check, and the cpuset question above settled.
   The network, millicores, and governor it waited on have landed.
3. Claim-time cache for inline outputs, Q=1, per-submitter index, hits
   and named misses in `queue --explain` and the job record (served from
   cache, action key, evidence), presence check, GC roots, tombstones.
4. Replica records and quorum scheduling, failure serving, sampled
   re-verification. Acceptance: a deliberately nondeterministic profile
   conflicts and tombstones; a timeout non-votes; a stricter policy tops
   up a Q=1 entry.
5. CAS inputs and large outputs on the chunked store, content-keyed;
   canonical stripped checkout if same-tree dedup is worth its own
   sandbox version.
6. Cached wiring: doctor identity and same-filesystem detection at claim
   time, cache mounts and environment, leased target handoffs with
   ceilings, and a `CacheReceipt` in the attempt, the ledger row, and
   `queue --explain`. Acceptance: a second run is fast, earns full CI
   credit beside its receipt, and still earns no action-cache entry or
   quorum; an inactive daemon runs plain with the reason recorded, while
   contradictory custody refuses by name.
7. Buck-re gateway spike, then wiring only on its proofs: RE through a
   re-originating gateway, credentials outside the container, and a
   job that can reach the named destinations and nothing else (no DNS,
   no default route, a refused second destination) shown by trying.

## Decisions needing the owner

1. Default quorum and where Q>=2 is required (proposed: Q=1 successes,
   Q>=2 to serve failures, sampled audit on top).
2. Is `deterministic` administrator-only per profile (proposed), or may a
   submitter request caching of a profile the administrator has not
   asserted?
3. Cross-submitter hits ever, e.g. for public inputs with proof of
   possession, or per-submitter forever (proposed)?
4. Cache size and retention ceilings, and whether entries outlive the
   1,000-terminal-jobs record retention (proposed: yes, bounded by their
   own ceiling and expiry).
5. Platform granularity: is `linux/amd64` plus labels enough, or should
   the worker assert a CPU feature level into the platform string?
