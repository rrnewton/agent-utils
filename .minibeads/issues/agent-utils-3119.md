---
title: 'store-transfer-routes: immutable manifests, classification before availability'
status: closed
priority: 1
issue_type: feature
labels:
- local-ci-hub
created_at: 2026-12-16T17:44:56Z
updated_at: 2026-12-16T17:44:56Z
closed_at: 2026-12-16T17:44:56Z
---

# Description

[galaxy_preview_int] First store slice, with no live transfer. Bundles and
evidence have outgrown the small calls that coordinate work, so bulk bytes
need a store beside those calls. Three routes cover the cases and they
don't carry the same trust: a managed internal object store, a direct
pull between trusted machines, and private external staging for approved
content whose receiver may be offline. The dangerous version of this
feature picks by availability and lets a broken bucket send internal
source somewhere nobody approved. This slice therefore builds the policy
before any connector, while there's no transport to tempt anyone into
wiring around it.

The existing store-wire boundary turned out to be sound in shape and
unsound in operations, and it's worth keeping those apart. The hub owns
semantics while a downstream subprocess owns transport, credentials and
private deployment configuration; limits arrive in a `hello` exchange,
protocol errors poison the session, and refusals stay disjoint from test
results. But `ci-hub-store-wire/v1` appends ledger events and fetches one
bounded base64 object. It has no upload, existence check, time to live or
delete, so this slice stretches neither the trait nor its frozen refusal
classes. A bulk connector gets its own versioned contract when one exists.

# Design

- `store-transfer-manifest/v1` names exact, immutable bytes by digest,
  with ordered chunks, the chunker (a closed FastCDC profile beside its
  sizes, since sizes alone don't reproduce boundaries), compression,
  creation, an optional expiry and a classification. New large blobs
  should use parallel BLAKE3-256; SHA-256 stays for content already
  addressed that way, and an interop SHA-256 may ride beside a BLAKE3
  address, never as   the object key. There's no filename, path, bucket or key to leak, and
  unknown fields refuse. Every construction path revalidates the whole
  list, so deserialization can't sneak past the chunker.
- Selection judges classification first, then the machine boundary, then
  expiry, and only then availability. The internal store goes first
  because it removes the coordinator as the shared bottleneck and works
  while the receiver sleeps. A direct pull follows: the receiver dials
  because only it knows its inventory, each machine pins the other's
  enrolled key, the sender records a grant for that receiver and
  manifest, and the route carries an object bound like the other two.
  Private Cloudflare R2 staging comes last, encrypted for the receiver
  before any upload and scoped to one transfer prefix.
- Crossing to the external route takes two yeses. The classification
  approves the content and references its decision opaquely — a
  domain-separated SHA-256 of the record the control plane holds, never
  the record's text, because canonical bytes go wherever the manifest
  goes and a name screen would only catch names somebody already
  listed — and the caller consents to the external route for this
  transfer. Internal-only content can't go external however broken the
  internal routes are, even with consent, and a direct path to a
  trusted external machine isn't a loophole.
  Undecided content, which is where raw transcripts and worker logs sit
  until somebody decides, judges no route at all.
- A fallback isn't silent. The winner carries every skipped route's
  refusal, and a report with no winner names all three in order. Policy
  outranks configuration in that record, so missing external staging
  still reads as a classification refusal rather than a bucket somebody
  could fix into a boundary crossing.
- Packaging differs by route on purpose: one whole bundle to the managed
  store, missing chunks directly, and one encrypted bundle of missing or
  full content externally, depending on whether the receiver's inventory
  is known. Cited evidence may carry no expiry, while content expiring sooner
  than a store's shortest accepted life skips that store instead of being
  kept too long.

Nothing hashes a payload, signs a manifest or moves a byte; beside the
manifest digest, the module hashes only an approval record, so that
text can stay home. The manifest digest binds the classification so an
authenticated control plane has something exact to carry, and a
connector must still resolve the approval reference, prove the route
facts a caller only claimed, and verify each chunk before committing
it. Calling any of those done here would be the dishonest version of this slice.

# Acceptance Criteria

- [x] Manifests round-trip with an exact field set, and malformed
  digests, approvals, stamps, totals, versions, fields and chunk lists
  refuse by name on both construction paths. Repeated chunks stand only
  where their sizes agree, and each chunker judges its own list.
- [x] The internal store wins first, a broken or unsuitable store falls
  to the direct path with its refusal recorded, and expiry binds every
  route while a store's minimum life binds that store alone.
- [x] Internal-only content reaches no external route when every internal
  route fails, undecided content judges nothing, and approved content
  needs consent for this transfer before external staging is judged.
- [x] Trust preconditions — shared read, both authorizations, both
  direct pins by their own names, scoped grant, encryption, scoped
  credentials and every route's object bound, the direct one included —
  refuse by name before availability does, with the receiver dialing the
  sender rather than answering a dial.
- [x] FastCDC carries `fastcdc-2020-nc2-seed0` from a closed list beside
  its explicit sizes. Another revision, level or seed, a private name,
  a missing profile and a profile on another chunker all refuse, and
  the chunking slice owes test vectors before it produces a manifest.
- [x] An approval reaches canonical bytes only as an opaque reference.
  Names, issue references, paths, URLs, the old free-text field and
  near-miss digests refuse on both paths without echoing the input, and
  swapping approvals still changes the manifest digest.
- [x] Docs state plainly that no connector, hasher, signature, approval
  store or live route exists. Local-ci-hub 0.3.0 stays Rust-only for this
  module, with the CLI and Python surface unmoved.

# Notes

## Later slices, not this issue

A versioned bulk connector with parallel hashing and verified atomic
commits; the internal ownership, authorization, quota and life decisions
that public code can't make; a direct transfer measured on real networks;
external staging tested live, including delete-after-download; and
control-plane authentication, approval-record resolution and the attempt
record. If the donor queue or the job farm adopts the module, it should
move to a shared crate first, since neither should depend on the CI hub to move a bundle. Each slice
needs its own issue when it's taken up.
