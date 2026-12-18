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
