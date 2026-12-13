# farmd: one scheduler trait, a dumb reference, HTCondor, and upload quarantine

Design for #3008 job-farm-prototype, 2026-12-13, recording two owner
decisions. The hand-rolled farm may exist **only behind the exact farmd
trait and CLI that HTCondor would answer**, as a dumb reference scheduler;
and **untrusted workers never write the CAS** — one presigned quarantine
upload or a coordinator stream, trusted direct CAS only. This slice lands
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

## Uploads: trusted direct CAS, everyone else quarantined

Trust comes from the credential and enrollment record, never a payload.
Before any grant, the worker declares one output's exact whole-content
SHA-256 and size (`UploadIntent`, bound to job, fenced generation, worker,
declared path); the declaration and its ceiling are checked first, so a
grant binds exact content rather than a ceiling to explore.

- **Trusted, direct CAS.** Scoped grants per job, generation, and declared
  output — chunk keys derived from the declared manifest — never a standing
  bucket credential, and every chunk hash-checked on write. Dedup is a
  trusted-worker privilege.
- **Untrusted, one presigned quarantine upload.** Short-lived (an hour at
  most, shorter when size allows), one PUT, one coordinator-chosen key
  `quarantine/<job>/<generation>/<random upload id>` — never the content
  hash (a dedup existence oracle and squatting target) and never the path —
  no read, list, or delete. Where the store supports signing content length
  or checksum and a create-only condition, the minting slice signs them;
  the contract does not depend on them.
- **Untrusted, coordinator stream.** The coordinator reads, caps at the
  declared size, and hashes as it goes. The fallback when there is no
  object store, the output is too slow for a grant, or it exceeds a single
  PUT; inline outputs always take this route, whoever ran them.

Why not direct CAS with hash-checked writes for everyone? Content
addressing then stops wrong bytes under a hash, but the writer still learns
what the store already has, can fill it with valid chunks no job declared,
and must hold a store credential on a box we do not trust. Quarantine costs
untrusted dedup and a coordinator copy on promotion; that is the boundary's
price, not a bug to optimise around with a HEAD endpoint.

"One upload" is a state machine, not a URL property: most presigned URLs
can be presented again until expiry. `QuarantineUpload` is `issued`, then
exactly one arrival — hashed and counted by the coordinator, checked
against the current fenced generation and the declared hash and size — is
`verified` or terminally `rejected`, and a verified upload is `promoted`
once, the coordinator chunking or copying it into the CAS and deleting the
quarantine object. A replay, even of identical bytes, refuses; a new grant
is a coordinator decision under fencing, not a worker retry. Plans are
constructed only by `plan_upload` and are not serialisable, so an untrusted
direct-CAS plan cannot be built or deserialised, only refused; a persisted
grant rebuilds through the same function against its issue time.

What quarantine does not prove: that an untrusted worker computed the bytes
honestly, ran the profile, or is one machine rather than a Sybil farm. It
proves the bytes received are the bytes claimed, bounded and fenced. Result
trust remains the manifest note's separate problem (signed results, a real
majority rule, one vote per enrolled host), and its trusted-worker quorum
function must still not be reused for untrusted capacity. Downloads are
likewise not settled here: an untrusted worker fetching inputs needs
scoped, per-job read grants with no listing, in the CAS slice.

## Slices

1. This contract: trait, reference behind it, quarantine types and tests.
2. Chunked CAS for trusted workers (scoped grants, artifact manifests,
   mark-sweep GC), `collect` streaming, per-job input read grants.
3. Quarantine wiring: presigned minting against the chosen store (single
   PUT limits and create-only support measured, not assumed), coordinator
   stream, promotion, sweep of expired and rejected objects, persisted
   grants. Acceptance: replayed URL refused, wrong bytes rejected and never
   in the CAS, stale generation refused, no untrusted credential can list
   or read the store.
4. HTCondor backend behind the trait, judged by the unchanged acceptance
   suite plus the spike gates (intended-network CCB, wrapper
   suspend/cancel, plugin credential isolation, enrollment and revocation,
   ad-versus-inventory cross-check).

## Decisions needing the owner

1. Which store presigns (and therefore single-PUT ceiling, create-only and
   checksum signing), or coordinator-stream only until a store exists?
2. Backend selection surface when HTCondor lands: a config file naming the
   backend, proposed, over a per-command flag a script could disagree on.
3. Untrusted result trust (quorum, Sybil, public-work-only) before any
   untrusted enrollment — quarantine alone must not be read as readiness.
