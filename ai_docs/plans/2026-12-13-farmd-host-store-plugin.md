# farmd: the host object store is a plugin, credentials stay on the host

Status: contract landed, nothing wired (#3008 job-farm-prototype).
`rs/farmd/src/host_store.rs` carries a generic `HostStore` trait, the
handshake and upload manifests, and `CommandStore`, an
operator-configured process plugin. No claim, report, collect, or CLI
path calls it yet, and no site plugin ships here.

## Why a plugin, and why this tree cannot name one

A large output should not have to travel through the coordinator, and
the store a site actually has is usually reachable only with that
site's host identity, client, and network. Linking such a client in
would make a reusable tool carry one site's dependencies and names;
handing its credential to the job would be worse. The split is:

- **farmd decides what content may be stored.** An `UploadManifest`
  has private fields, no general constructor, and no deserialisation.
  It is built only from a trusted direct-store `UploadPlan` or one
  large file of a verified quarantine `Promotion`
  (`2026-12-13-farmd-scheduler-trait-quarantine.md`). Inline outputs,
  undeclared paths, and unpromoted files refuse by name, so the
  boundary cannot be called into a standing upload oracle. A slice
  that authorises input or chunk uploads adds its constructor beside
  these, with its own proof.
- **A plugin on the host decides how the store is reached.** It is an
  ordinary process, never a dynamic-library ABI, maintained where its
  client and credential belong and in whatever language that client
  wants. This tree names no site, store, bucket, namespace, endpoint,
  or credential; the handshake does not even carry a plugin name,
  because farmd acts on limits and verbs and a name would end up in
  logs and records that must stay neutral.

Where it runs follows from custody. On a trusted worker it runs
outside the job's sandbox, over staging the job can no longer reach.
For an untrusted attempt it runs on the coordinator, after quarantine
verification; the donor host never gets a credential, a key, or a
receipt. At collect time it runs wherever the collector is trusted to
read. Enrollment, not a payload, says which hosts those are.

## The contract

The plugin sees content, not work: a SHA-256, a size, the
farmd-derived key `objects/sha256/<2 hex>/<sha256>`, and one staging
path. No job, worker, submitter, profile, generation, or declared
path crosses, so store records and plugin logs cannot become a second
job record. A plugin may prefix its own namespace inside its store;
that namespace is site configuration, never farmd state, and the
reported key never changes. Content addressing makes a repeat after a
crash idempotent and keeps storage shape out of result identity, as
`2026-12-13-farmd-hash-addressed-manifest.md` requires.

Operator configuration is an absolute program plus arguments, an
explicit environment, and a deadline. No shell; the environment is
cleared first, so a plugin that needs host identity gets it from its
own configuration, never from farmd's environment by accident;
nothing a submitter sends reaches argv, environment, or key. The verb
is the final argument, one JSON request (`farmd/host-store-request/v1`)
goes to stdin, one bounded JSON answer comes back on stdout,
diagnostics go to stderr, and the deadline kills the whole process
group — a wrapper's store client must not outlive its transfer.

| Verb | Request adds | Answer |
|---|---|---|
| `manifest` | nothing | ceiling, put, get |
| `put` | upload manifest, absolute source | receipt |
| `get` | object, absent absolute destination | receipt |

The handshake runs at `CommandStore::connect`, before a job depends on
the plugin. `max_object_bytes` is the store's real whole-object
ceiling, measured by whoever maintains the plugin; farmd refuses an
oversized object before spawning a transfer that can only fail
part-way. Put is mandatory; a get-less plugin is legitimate where the
coordinator reads by another route, and says so at handshake instead
of failing at collect time. A missing object, a refused credential,
and a store failure are a non-zero exit with the reason on stderr,
never a receipt.

Verification is farmd's on both sides, in provided trait methods so it
cannot differ by site, and the raw transfers are sealed behind a private
supertrait so no caller goes around them. `put` checks the plan's
generation and expiry where the bytes land (neither is serialised to the
plugin), re-hashes a regular-file staging source (a symlink refuses:
farmd must hash the file the plugin opens, not a link a job planted;
length is judged from metadata first) before any plugin runs, and refuses
a receipt echoing other content. `get` takes an `AuthorisedRead` — a cache
hit already judged for this submitter, or a verified promotion, never
a bare hash or an unproved plan — refuses an existing destination, then hashes what
arrived and removes it whole on any mismatch, so no caller collects
unverified bytes through an error path. The plugin adds its own checks —
hash the source, publish nothing on a mismatch, and abort a `get` the
moment more than the exact declared bytes arrive — because farmd's check
cannot cover bytes swapped in staging after it ran, and post-hoc
rejection is not a quota on staging.
`existed` may be true only when the stored length matches, and the
store's own checksum too where it has one. It is dedup information:
trusted and coordinator eyes only. What a verified hash proves is that
the bytes are the declared bytes, never that an untrusted worker
computed them honestly; quorum remains its own problem.

## What this settles, and what it does not

Presigning stops being the load-bearing question the quarantine note
left open. Trusted and coordinator transfers need no signed URL at
all — the credential never leaves the host process that already holds
it. A presigned untrusted route becomes an optional bandwidth
optimisation, still allowed only where the store enforces exact
length, create-only, one PUT, and a completion attestation; the
coordinator stream is the default that needs none of those proofs.

Deliberately absent: listing, a presence probe (an existence oracle
and a race), delete and retention (the garbage-collection slice owns
them, and a plugin credential may well be get/put only), and
chunking. That last one is a real open seam, named rather than
papered over: the authorised unit today is one whole declared output,
while the manifest's `StorageRef` anticipates a chunk manifest. A
whole-object store needs no chunk manifest — the key is derivable from
the content hash — so the wiring slice must choose with numbers:
whole objects until a ceiling or a measured dedup win says otherwise,
or chunking above this same trait, storing chunks as objects under a
constructor that authorises a chunk list. Either way the plugin
protocol does not change, which is the point of putting the boundary
at objects.

## Wiring slices

1. Trusted large outputs: operator configuration, staging in host
   custody after the attempt ends, a deadline sized from bytes, the
   receipt recorded only after `put` returns, claim refusal when a
   configured plugin's handshake fails, collect streaming through
   staging. Acceptance: a job can reach neither plugin, credential,
   nor staging; a killed worker mid-upload retries to the same key; a
   corrupt stored object refuses at collect.
2. Quarantine promotion through the coordinator's plugin, with the
   persisted ledger the quarantine note specifies.
3. The whole-object-versus-chunks decision, measured, and the
   `StorageRef` it implies; retention and garbage collection over
   content keys, including what a get/put-only credential cannot sweep.
4. One real site plugin, maintained outside this tree, judged by the
   same tests the fake plugin in `rs/farmd/tests/host_store.rs` passes
   plus its store's ceiling, idempotence, and credential refusal
   measured rather than assumed.

Decisions needing the owner: whether collect may require a plugin on
the collecting host or must always have a coordinator relay; the
transfer deadline policy; and how long stored outputs outlive the
terminal-job record retention.
