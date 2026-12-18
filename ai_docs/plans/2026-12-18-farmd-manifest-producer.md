# The manifest producer, before anyone builds it

Design for the slice after the dark validate request. No farmd code
here, because the pool lane owns the executor and lease wiring.

The producer is a pure function from a configured profile plus one
image inspection to either a `ProfileManifest` or a named refusal.
It reuses the executor's inspection and validation rather than
parsing configuration again. Host profiles refuse, unresolved or
multi-platform images refuse, and `{job_id}` refuses, while one bad
profile leaves a node's other profiles advertising ordinary work.

Two schema decisions come first. A cpuset enters the manifest, since
differently pinned profiles mustn't share a fingerprint, and the
virtual-machine executor carries guest image, kernel, and shape
rather than pretending to be a container. Cached mode needs worker
configuration for run mode, lease root, cache mount, and ceiling
before its producer can exist; a hermetic-only producer is separable
only if a consumer appears first.

Inspection runs at configuration load and again in the wrapper. Poll
time would pay the runtime repeatedly and go stale between polls,
while load alone couldn't catch a replaced image. The advertisement
carries the load-time fingerprint, and the wrapper re-derives it and
refuses on any difference, which is what makes the claim checkable.

The lease consumes the manifest the wrapper just re-derived, never
one from an advertisement or a request. Its pair identity joins the
fingerprint with checkout and target facts, and the receipt records
both. Tests need golden fingerprints, each refusal, a replaced image
between load and run, and proof that a bad profile doesn't break its
neighbours. Farm compilation and the pool lane's word come before
staffing any of it.

The fingerprint is required in the envelope for validate work, not
optional beside it, and the wrapper refuses an envelope whose
fingerprint it can't re-derive. Pair identity is a hash of that
fingerprint with checkout tree, target ceiling, and cache mode, so
neither half can be swapped alone. The advertisement set is mode
kind, leased eligibility, fingerprint, and image digest together or
none of them, on both surfaces. Producer inputs are the configured
profile, one image inspection, host controllers, and the shape; no
request field can influence them. The machine schema carries guest
image and kernel digests, virtual CPUs, memory, delegation recipe,
and bus-masking version, because a container-shaped record can't
prove a machine.

Warmth isn't identity. A persistent target may be reused only under
the same pair identity and custody record, with its previous attempt,
tree, and teardown proof named; a target whose custody is unknown is
discarded rather than warmed. The fingerprint's source is always the
wrapper's re-derivation from configuration and inspection, while the
envelope and advertisement carry claims to compare with it. Drill
eligibility keys on that fingerprint and shape in farmd's trusted
state, so a producer change that moves either one needs a new drill.

The remaining items stay explicit: image inspection has one owner and
a timeout, configuration reload invalidates advertisements before
new matches, and receipts record producer version, pair identity,
custody outcome, and whether the target was warm or fresh.
