# The manifest producer

Design only; the pool lane owns executor and lease code. One producer
function computes every fingerprint from configured profile, image
inspection, host controllers, and shape. Advertisements, envelopes,
receipts, and drill records only copy that value, and the wrapper
recomputes it before trusting any copy. No request field can influence
the computation. Host profiles, unresolved images, and `{job_id}`
refuse without breaking neighbouring profiles.

The schema gains a typed cpuset and a machine executor first. A
machine record carries guest image and kernel digests, virtual CPUs,
memory, delegation recipe, and bus-masking version. Cached mode also
needs run mode, lease root, cache mount, and ceiling.

Validate envelopes require the fingerprint, and the wrapper checks it
against its recomputation. The advertisement set is mode kind, leased
eligibility, fingerprint, and image digest together or none, on both
surfaces; reload invalidates it before new matches. Pair identity
hashes submitter, repository, fingerprint, target ceiling, and cache mode, not checkout
tree, because a warm pair should survive ordinary tree movement.
Custody records the tree and previous attempt separately, and unknown
custody discards the target. Drill eligibility keys on fingerprint
and shape, receipts name warm or fresh. The journal key is pair identity plus attempt id, written only by the wrapper, custody first and journal second, so a crash between them discards the target; advertisements never write journal records. Remaining work is executor configuration, the collector, probe nodes, and lease wiring; tests need golden
fingerprints, refusals, replaced images, and broken custody.
