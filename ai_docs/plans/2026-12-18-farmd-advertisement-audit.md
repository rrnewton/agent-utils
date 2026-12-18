# What can land before the leased mode

Audit of step 3 in `2026-12-16-validate-spool-typed-request.md` (#3146)
against main `e593425bee`. No code, no live submission, and no credit.

The dark typed request can land first, because universal refusal is
the point of landing it dark. `validate_spec` already runs at submit
and again for stored records, and the HTCondor wrapper validates the
job before running anything; the envelope writer only needs its own
call. Whether to freeze the schema before spool data settles its caps
is a choice, not a dependency. The advertisement is different:
farmd shouldn't advertise a fingerprint before something honestly
produces one.

## The exact conflicts

1. **Submit can't judge a profile it hasn't seen.** `validate_spec`
   takes no configuration, the server knows profiles only through
   advertisements, and both backends queue work with no worker view.
   Dark refusal is therefore universal and simple. Once a leased
   mode exists, a known unambiguous view with no fit may refuse at
   submit, while an empty or ambiguous view still queues and simply
   never matches an ineligible worker. Deliberate queueing stays,
   since an inserted ad mustn't buy a denial of service, and the
   worker's recheck remains the real gate.
2. **No manifest producer, and cached needs configuration first.**
   No production code constructs `ProfileManifest`; the lease core
   takes one from its caller. Worker profiles carry no run mode,
   lease root, cache mount, or target ceiling, and the manifest has
   no cpuset field, so fingerprints without that decision would let
   differently pinned profiles share one. A hermetic-only producer
   is separable if it refuses cpuset, `{job_id}`, and unresolved
   images, but bundling it with lease wiring avoids freezing a
   producer whose only consumer may reshape it. Host profiles yield
   no fingerprint, and one bad image mustn't break a node's other
   profiles.
3. **An advertisement is a claim.** `validate_ad` can't tell a lie
   from a fact, and startd attributes go stale when configuration
   changes. The wrapper already reloads configuration and rechecks
   admission, so it must re-derive the fingerprint and compare the
   request's expectation before running. Fingerprint and image
   digest arrive together or not at all. `ProfileAd` has no executor
   kind, so the producer and wrapper carry the host argument.
4. **Two surfaces, different failure modes.** The reference worker
   builds ads from configuration, while HTCondor reconstructs them
   from tokens and silently skips tokens it can't read. An extended
   token against an older coordinator would drop a profile quietly,
   and submit's exact `member(...)` requirement changes beside
   `static_fit`. Strict JSON records only close out a worker that
   actually sends the optional field.
5. **Snapshots, toolchains, and host facts have no producer.** The
   pin set hashes a tree, the translator emits no pin hash, and no
   channel provisions or verifies snapshots. Cache receipts are a
   pure contract too, and cgroup and namespace facts aren't probed
   into an ad. Held digests stay out until provisioning exists.
6. **Caps are a chain, not a number.** The translator allows a
   1 MiB plan, the reference server caps request bodies at 256 KiB,
   HTCondor pretty-prints an envelope under a 1 MiB read cap, and
   health has its own 1 MiB record bound. Fourteen spool plans later
   measured 9.6 to 26.8 KiB with at most 82 changed paths, beside
   the earlier 27 KB broad plan, so paths still aren't settled.

## A separable sequence

- Land `SubmitBody.validate` dark when its caps are chosen, with
  universal refusal at submit, envelope write, stored-record load,
  and wrapper start. Default absence must not move ordinary body
  hashes.
- Build manifests with the lease wiring, or take the hermetic-only
  producer first if a consumer appears. Reuse the executor's image
  inspection, and decide when it runs, since poll, load, and print
  time each go stale differently.
- Advertise a payload-free run-mode kind, a leased-eligibility fact,
  fingerprint, and image digest together on both surfaces. Cached
  alone doesn't prove a lease, and neither do the hashes, so
  `validate_ad` checks the set's consistency while the wrapper
  re-derives and agrees before running. Host profiles and a container
  whose image won't resolve advertise none of the set and keep their
  ordinary work. Server-only acceptance earlier would only store
  claims nobody can produce or check, so server first means deployment
  order within this slice. Toolchain and host facts need producers.
- Leave snapshot channel and held digests out until provisioning
  exists.

The sampler counts heads without submitting. These fields are what a
worker would have to prove before a shadow could mean anything.
