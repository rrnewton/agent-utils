# The manifest producer

Design only; the pool lane owns executor and lease code. The producer
is pure: configured profile, one image inspection, host controllers,
and shape in, manifest or named refusal out. No request field can
influence it. Host profiles, unresolved images, and `{job_id}`
refuse without breaking neighbouring profiles.

The schema gains cpuset and a machine executor first. A machine
record carries guest image and kernel digests, virtual CPUs, memory,
delegation recipe, and bus-masking version. Cached mode also needs
run mode, lease root, cache mount, and ceiling in configuration.

Inspection runs at load and again in the wrapper, which is the
fingerprint's only source. Advertisements and envelopes carry claims
to compare with that re-derivation; validate envelopes require the
fingerprint. The advertisement set is mode kind, leased eligibility,
fingerprint, and image digest together or none, on both surfaces.
Reload invalidates advertisements before new matches.

Pair identity hashes fingerprint, checkout tree, target ceiling, and
cache mode. Warmth needs custody too: previous attempt, tree, and
teardown proof, or the target is discarded. Drill eligibility keys
on fingerprint and shape in farmd's trusted state, so a producer
change moving either needs a new drill. Receipts record producer
version, pair identity, custody, and warm or fresh. Tests need golden
fingerprints, each refusal, replaced images, and bad neighbours.
