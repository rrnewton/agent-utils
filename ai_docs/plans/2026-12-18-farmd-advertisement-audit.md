# Why the typed request isn't separable yet

Audit of step 3 in `2026-12-16-validate-spool-typed-request.md` (#3146)
against main `e593425bee`. No code, no live submission, and no credit.

The dark `SubmitBody.validate` object can't land first, because the
design refuses it for every profile mode that exists and the leased
checkout still isn't a mode. `checkout_target_lease.rs` has the pair
lease, but nothing connects it to a worker profile, and the wrapper
has no validate runner to refuse a request in. The advertisement
step has the same shape one level down: `ProfileManifest` is a pure
contract that no production code builds. Adding fields first would
give the wire somewhere to put numbers nobody can honestly compute.

## The exact conflicts

1. **No manifest producer.** `ProfileManifest` appears only in
   `manifest.rs` and its tests. The executor knows the image, argv,
   and sandbox recipe, but it never resolves the per-platform image
   digest, expands placeholders into a manifest, or hashes one, so a
   worker can't advertise a fingerprint today. The lease core takes
   a manifest from its caller, which is exactly the wiring that's
   missing.
2. **Two advertisement surfaces.** The reference worker builds
   `ProfileAd` from configuration in `worker.rs`, while HTCondor
   reconstructs it from `name:class:network` startd tokens in
   `htcondor.rs`. A fingerprint field needs a token grammar, a
   STARTD_ATTRS decision, and a refusal for a node that can't prove
   one, or the pool backend would silently advertise less than the
   reference worker.
3. **Strict records close the old direction.** `ProfileAd` denies
   unknown fields, so a new worker against an older server fails
   the claim parse. That's the closed direction the limits field
   already chose, but it makes deployment order part of the design:
   server and coordinator first, workers after, with absent meaning
   "no manifest" rather than "not yet upgraded" only if the rollout
   can tell those apart.
4. **Host profiles have nothing honest to hash.** The manifest module
   says so plainly. The ad therefore needs an optional fingerprint
   whose absence refuses validate matching, not a placeholder a
   matcher might compare equal across boxes.
5. **Snapshots don't exist as a channel.** The pin set hashes a tree
   in `scripts/validate_pin_set.py`, and the translator still emits
   `pin_set_sha256: null`. Nothing provisions, holds, or verifies a
   snapshot, so held digests would be a field with no producer and
   no consumer. Toolchain versions have the same problem outside
   the cache receipt.
6. **The plan cap still waits on data.** The translator caps a plan
   at 1 MiB and the HTCondor envelope reads at most 1 MiB total, so
   an inline plan plus the record can't share that bound. Real spool
   sizes have to settle both numbers before the request freezes.

## A separable sequence

- Build the manifest from a configured container profile in the
  executor, with refusal tests for an unresolved digest, a host
  profile, and a placeholder the manifest can't carry. This is pool
  work, and it should land with the lease wiring that consumes it.
- Advertise the optional fingerprint and image digest on both
  surfaces, server first. `validate_ad` bounds them as SHA-256 ids
  and refuses a fingerprint beside a host-shaped record only if the
  record can prove the shape; otherwise absence is the refusal.
- Leave snapshot channel and held digests out until provisioning
  exists. A held digest is a preference in the design, so its
  absence can't block matching, and adding it early buys nothing.
- Land `SubmitBody.validate` dark only when the leased mode and its
  wrapper runner exist to refuse it at submit, in the envelope, and
  again before rendering. Until then the translator's report is the
  contract, and its refusals are the data the schema needs.

The sampler doesn't change any of this. It counts heads without
submitting, and its receipts already record what the local run
proved; the fields above are what a worker would have to prove
before a shadow could mean anything.
