# farmd: one scheduler trait, a dumb reference, HTCondor, and upload quarantine

Design for #3008 job-farm-prototype, 2026-12-13, recording two owner
decisions. The hand-rolled farm may exist **only behind the exact farmd
trait and CLI that HTCondor would answer**, as a dumb reference scheduler;
and **untrusted workers never write the CAS** — one upload capability per
attempt, under a single-upload quota, trusted direct CAS only. This slice lands
the trait with the reference backend behind it (`rs/farmd/src/scheduler.rs`,
the CLI rerouted through it, same commands, flags, records, and refusals; a client command now reads its token once rather than per request), the pure
upload contract (`rs/farmd/src/quarantine.rs`), and this note, beside the
manifest contract in
[2026-12-13-farmd-hash-addressed-manifest.md](2026-12-13-farmd-hash-addressed-manifest.md).
No HTCondor backend, store, presigned-URL minting, or untrusted enrollment
is built here, and nothing below should be read as claiming one.

## The trait is the client CLI, exactly

`Scheduler` has six methods — `submit`, `status`, `queue`, `cancel`,
`wait`, `collect` — the client commands, no more. A test pins
`CLIENT_VERBS` against the CLI usage, so a seventh client command cannot
appear on one side only. `wait` is provided by the trait (poll `status`,
one timeout name, terminality in one place), never per-backend; `queue`
returns the whole visible queue with explanations, pagination being
backend-internal; `collect` takes the output directory so a CAS backend
streams and hash-verifies large outputs instead of buffering them to
satisfy an in-memory return type.

Farmd owns the vocabulary on both sides: job ids, `queued|running|
succeeded|failed|could_not_run|cancelled|aborted`, explanations, named
refusals, idempotent submit (same submitter and key and body returns the
same job; a changed body refuses), per-submitter visibility, fenced
attempts. A backend id (cluster/proc) lives in that backend's durable
mapping and never in a caller-visible record. A capability only one
backend has is expressed in these records or does not ship — that clause
is the point of the trait, and the thing review should hold both backends
to. Responses stay the JSON the CLI prints, because the records inside are
already typed and validated where acted on; a typed envelope per verb
would be a second place to drift, at the cost (stated) that the compiler
does not check envelope keys.

Provisioning is outside the trait, deliberately. `serve`, `worker`,
`token`, `identity`, `doctor`, `ping`, `governor`, and `unit-templates`
start, provision, or diagnose the reference (`ping` answers any role and
reads no job; the landed governor is worker-local admission, advertised
in the worker record, not a client verb); HTCondor
has its own daemons, IDTOKENS, and enrollment. One interface over both
would hide the real operational difference behind a lowest common
denominator. Worker-internal verbs are likewise absent: `claim`/`renew`/
`report` and log/blob transfer are the reference wire, where HTCondor has
the schedd/startd protocol and a file-transfer plugin.

## The reference stays dumb

`ReferenceScheduler` is a client of the existing loopback-or-unix queue server:
one locked file-per-record queue, pull workers that dial out, fenced
leases, fit plus fairness, no wide area. It is the executable specification
and the no-external-system fallback. It must not grow what HTCondor already
has — NAT traversal, an encrypted daemon protocol, matchmaking with
partitionable slots, an ad registry — because a second WAN scheduler is
exactly what the decision refuses. New farmd semantics (manifests, cache,
quorum, quarantine) belong above or beside the trait, shared; if a feature
can only be built inside the reference server, it is probably the WAN
scheduler growing back and needs the owner, not a slice.

## HTCondor behind the same trait: the shape, and what is proven

A disposable HTCondor 25.0.15 spike (2026-12-12, scratch pools, throwaway
keys) proved the hard parts locally: keyless or self-key-only execute
boxes (advertise+read IDTOKEN; never POOL, never DAEMON scope, which could
submit), config-distributed `jti` revocation, CCB connection reversal on
loopback, schedd-mediated suspend/continue, collector ads with custom
attributes and ~121 s expiry, 512 MiB native transfer, and a CAS
file-transfer plugin that chunked, deduped 15 of 16 chunks, verified every
hash, and held the job on a corrupted chunk. Load-bearing caveats: CCB is
reversal, not a relay (the submit side must accept inbound TCP;
private-to-private unsupported); the real second-machine run was blocked by
that network resetting arbitrary-port TCP past a few KB, so the
intended-network run is still a production gate; collector ads are not
bound to identities by default (a fake ad was accepted), so inventory of
record is ours; and suspend/cancel through the container wrapper, plugin
credential isolation from the job, enrollment/rotation, and shared-port
behaviour are unproven.

The mapping, verb by verb, with what stays ours either way:

| Verb | Reference | HTCondor |
|---|---|---|
| `submit` | locked queue, blob staged | durable key/record first, then schedd submit; profile/classes/labels as requirements, bundle by CAS ref or native transfer |
| `status` | record + explain | record joined with schedd job ad; `JobStatus`/hold translated, never leaked |
| `queue` | cursor pages | schedd + collector query, cross-checked against our inventory (ads are claims) |
| `cancel` | tombstone, worker stops | `condor_rm`/vacate via schedd; terminal refusal ours |
| `wait` | trait-provided | trait-provided, identical |
| `collect` | log + blobs, hash-checked | log + CAS/quarantine-promoted outputs, hash-checked, streamed |

Ours in both: the job/profile/result manifests and action keys, idempotency
and job records, cache and quorum, profile containment (the per-job
sibling container through farmd), governor admission published as one
attribute, enrollment and trust records, the CAS and quarantine, and every
explanation a human reads. HTCondor's, where it runs: matching, leases and
claim channels, NAT traversal, daemon authentication and encryption, slot
partitioning, image pull and cache eviction through the shim. The backend
slice is judged by running the reference acceptance suite against it
unchanged — same CLI, same records, same refusals — plus the spike's open
gates; a backend that needs its own friendlier tests has failed the trait.

## Uploads: trusted direct CAS, everyone else one quarantined upload

Trust comes from the credential and enrollment record, never a payload.

- **Trusted, direct CAS.** Scoped grants per job, generation, and declared
  output — chunk keys derived from the declared manifest — never a standing
  bucket credential, and every chunk hash-checked on write. Trusted is not
  unbounded: the same ledger spends (job, generation, path) on the first
  plan (and excludes a quarantined capability for that generation, and the
  reverse), the intent must name the fenced attempt the caller built from
  the credential and live lease, a large output must declare `max_bytes`,
  and the plan expires within a day, checked again where the bytes land.
  Dedup is a trusted-worker privilege, one declared output at a time.
- **Untrusted, one capability for one upload.** Before anything is minted
  the worker declares the attempt's *complete* produced-output set, large
  and inline (`OneUploadIntent`: job, fenced generation, worker, every file's path,
  exact SHA-256, size, and execute bit, plus the exact bundle carrying
  them). The coordinator checks the declarations and their per-file
  ceilings, then `UploadLedger::issue` — the capability's only constructor,
  so issuing and spending the attempt are one act — grants at most one
  capability per (job, generation). The bundle then travels by one
  presigned PUT to one coordinator-chosen quarantine key
  `quarantine/<job>/<generation>/<random upload id>` — never the content
  hash (a dedup existence oracle and squatting target), never a path, no
  read, list, delete, second key, or multipart initiation — or streams
  through the coordinator, which caps and hashes as it reads. Inline
  outputs ride the same bundle, each still capped at `BLOB_CAP` even with
  no ceiling declared: a per-file inline stream beside it would be a
  replayable route around the quota. Logs are not outputs and keep their
  own fenced, capped route. An untrusted output has no per-file route at
  all, which is what stops repeated grants from adding up to no quota.

**The single-upload quota** (`UploadQuota`) is explicit coordinator policy
with no default to inherit: most files, and most bytes bounding the bundle
as received *and* the extracted files in total, each — framing cannot
smuggle bytes past a files-only cap, compression cannot expand past a
bundle-only one, and policy sizes the cap with framing included. Per-file
declaration ceilings apply underneath, and a file with none declared is
still bounded by the quota. Whether a required output may be missing from
the declared set is the result manifest's judgement; the capability only
promises the set cannot grow afterwards.

**Expiry** is a deadline for the completed arrival, not for verification:
at most an hour for a presigned URL (shorter when size allows; a bundle too
slow for it streams), at most a day for the authenticated stream or a
trusted plan. The coordinator records when the PUT or stream completed, so an
on-time bundle verified late still counts and a late one — at or after
expiry — is refused however promptly it is checked.

**Replay** is refused at both points it can be attempted. "One upload" is
not a URL property: most presigned URLs can be presented again until
expiry. The ledger is keyed by (job, generation) alone, so a fresh upload
id, a route switch, or another identity reopens nothing, and an issued
capability spends the attempt even if it expires or is rejected — the
remedy is a new attempt generation, not a remint a worker can ask for
until one succeeds. `QuarantineUpload` then accepts exactly one arrival:
`issued`, then `verified` or terminally `rejected`, then `promoted` once.
A refused *declaration* spends nothing, because no capability existed to
replay.

**Quarantine promotion** is the coordinator's, from bytes it observed: it
hashes and counts the bundle, unpacks it, and compares every entry —
extra, repeated, altered, or mode-changed files reject the whole upload,
as do a stale generation and a bundle that is not the declared one. Only a
verified upload constructs a `Promotion`, carrying the bundle hash
promotion re-checks as it chunks large files into the CAS and copies
inline ones to coordinator blobs, records the artifacts, and deletes the
quarantine object.

The seams the CAS slice must not weaken, because the pure contract cannot
enforce them itself: presigning only where the store enforces the signed
exact content length, a create-only condition, and a single PUT, and can
attest when it completed — post-hoc rejection is not a quota, since the bytes have already landed, so a store
that cannot enforce those gets the coordinator stream; the ledger entry
persisted under the coordinator's lock before the capability is revealed
and kept as a tombstone until the job's retention ends, so a crash or a
concurrent request cannot mint a second; unpacking that caps extracted
bytes per file and in total as it reads, reports every entry, and refuses
non-regular entries and traversal. The persistence seam is in the contract:
ledger snapshot/restore for the tombstones and an upload record restored
only against its tombstone and the manifest declarations, re-running the
issue checks. Plans and capabilities are not serialisable, so a
worker-supplied one cannot be deserialised into existence; a trusted plan
is deliberately not restored, so a crash loses that path's grant rather
than reopening it.

Why not direct CAS with hash-checked writes for everyone? Content
addressing then stops wrong bytes under a hash, but the writer still learns
what the store already has, can fill it with valid chunks no job declared,
and must hold a store credential on a box we do not trust. Quarantine costs
untrusted dedup, a coordinator copy on promotion, bundling outputs that a
trusted worker would chunk in place, and a whole attempt when an upload
fails late; that is the boundary's price, not a bug to optimise around with
a HEAD endpoint or a friendly remint.

What quarantine does not prove: that an untrusted worker computed the bytes
honestly, ran the profile, or is one machine rather than a Sybil farm. The
quota bounds one attempt, not a worker or a farm — how many attempts an
untrusted identity may burn is admission policy, and result trust remains
the manifest note's separate problem (signed results, a real majority
rule, one vote per enrolled host), whose trusted-worker quorum function
must still not be reused for untrusted capacity. Downloads are likewise
not settled here: an untrusted worker fetching inputs needs scoped,
per-job read grants with no listing, in the CAS slice.

## Slices

1. This contract: trait, reference behind it, quarantine types and tests.
2. Chunked CAS for trusted workers (scoped grants, artifact manifests,
   mark-sweep GC), `collect` streaming, per-job input read grants.
3. Quarantine wiring: the bundle format and its unpacking caps, presigned
   minting against the chosen store (exact-length, create-only, and
   single-PUT enforcement measured, not assumed, or stream-only),
   coordinator stream, promotion, sweep of expired and rejected objects,
   the persisted ledger and grants, and the quota policy that sizes
   `UploadQuota` per class or job. Acceptance: replayed URL and remint
   refused across a coordinator restart, an over-quota or over-length PUT
   stopped by the store rather than rejected after landing, a late arrival
   refused, wrong or extra bytes rejected and never in the CAS, stale
   generation refused, no untrusted credential can list or read the store.
4. HTCondor backend behind the trait, judged by the unchanged acceptance
   suite plus the spike gates (intended-network CCB, wrapper
   suspend/cancel, plugin credential isolation, enrollment and revocation,
   ad-versus-inventory cross-check).

## Decisions needing the owner

1. Which store presigns (and therefore single-PUT ceiling, and whether it
   enforces exact length and create-only at all), or coordinator-stream
   only until a store exists? And the quota numbers: what files and bytes
   one untrusted attempt may upload, per class or per job?
2. Backend selection surface when HTCondor lands: a config file naming the
   backend, proposed, over a per-command flag a script could disagree on.
3. Untrusted result trust (quorum, Sybil, public-work-only) before any
   untrusted enrollment — quarantine alone must not be read as readiness.
