# The manifest producer

Design only; the pool lane owns executor and lease code. One producer
function writes every fingerprint, from configured profile, one image
inspection, host controllers, and shape. No request field can
influence it, and no other component computes a fingerprint of its
own. Host profiles, unresolved images, and `{job_id}` refuse without
breaking neighbouring profiles.

The schema gains cpuset and a machine executor first. A machine
record carries guest image and kernel digests, virtual CPUs, memory,
delegation recipe, and bus-masking version. Cached mode also needs
run mode, lease root, cache mount, and ceiling in configuration.

The producer runs at load, where its output becomes an advertisement
claim, and again in the wrapper, where that same function is the
authority. Validate envelopes require the fingerprint and refuse on
any difference. The advertisement set is mode kind, leased
eligibility, fingerprint, and image digest together or none, on both
surfaces, and reload invalidates it before new matches.

Pair identity hashes fingerprint, checkout tree, target ceiling, and
cache mode. It names what may be reused, while custody decides
whether reuse is allowed: previous attempt, tree, lease, and teardown
proof, or the persistent target is discarded. Warmth never chooses a
worker by itself. Drill eligibility keys on fingerprint and shape in
farmd's trusted state, so a producer change moving either needs a new
drill, and receipts record producer version, pair identity, custody
outcome, and warm or fresh beside the attempt they belong to. Tests
need golden fingerprints, each refusal, replaced images, bad
neighbours, and a warm target with broken custody.
