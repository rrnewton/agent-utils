# Store transfer routes (policy only)

Nothing here moves bytes yet. This is the first slice of bulk transfer
for the hub: a typed manifest for exact, immutable content, plus the
selector that decides which route may carry it. It lives in
`rs/local-ci-hub/src/transfer.rs`, it has no command, and no connector
consumes it. #3119 store-transfer-routes tracks the slice.

The problem is worth naming before the types. Bundles and evidence have
outgrown the small calls that coordinate work — donor bundles reach
256 MiB, CI evidence caps at 48 MiB by default, and team frames stop at
16 MiB — so bulk bytes need a store beside those calls rather than a
replacement for them. Three routes cover the cases, and they don't
carry the same trust. A managed internal object store suits two
internal machines, a direct pull suits two trusted machines that are
awake, and private external staging suits approved content whose
receiver may be offline. Picking among them by availability alone would
let a broken bucket quietly send internal source somewhere it was
never approved to go. Classification therefore goes first, and that's
the whole reason the selector exists before any connector does.

## What stays where it is

Only immutable, digest-named bytes move through a bulk route. Claims,
leases, ledgers, receipts, grants, outbox and seen sets, and databases
stay in their current control paths, because none of these routes
supplies their atomicity. The compile cache stays put too, since a
shared writable cache raises poisoning questions that digest names
don't settle. Raw transcripts and worker logs need an explicit data
decision first, because they may carry file contents, paths and leaked
credentials; until that decision exists, their manifest says
`undecided` and the selector judges no route at all.

## The existing boundary, and what isn't stretched

The downstream-connector boundary of `ci-hub-store-wire/v1` is sound,
and a bulk connector should keep its shape. The upstream binary owns
semantics, the downstream process owns transport and credentials,
limits arrive in a `hello` exchange and can only lower hard ceilings,
protocol errors poison the session, and refusals stay disjoint from
test results. Bucket names, endpoints and internal tooling then stay in
private deployment configuration, so the portable binary gains no
internal dependency.

Version 1 itself isn't sound for bulk, and this slice doesn't pretend
otherwise. Its `Store` trait appends ledger events and fetches one
bounded object; it has no upload, existence check, time to live or
delete. Fetches travel as base64 chunks of at most 1 MiB, the client
buffers the whole object, and one request runs at a time under a
30-second line deadline. A bulk connector needs its own versioned
contract that passes local file paths, digests, lengths and expiry
rather than bytes in JSON. Route refusals likewise carry their own
stable names in this module. Adding a policy refusal to the frozen v1
classes would record "this classification forbids an external route"
as though a connector had answered a malformed request.

## The manifest

`store-transfer-manifest/v1` names exact transferred bytes and nothing
that could leak where they came from. There's no filename, path, bucket
or object key, and deserialization refuses unknown fields, so a caller
can't smuggle one in beside the agreed shape. There's no free text
anywhere else in it either, which took a review to get right.

| Field | Meaning |
|---|---|
| `version` | Exactly `store-transfer-manifest/v1` |
| `address` | Algorithm and digest of the exact bytes |
| `sha256_interop` | Optional SHA-256 beside a BLAKE3 address |
| `classification` | Internal-only, external-approved, or undecided |
| `chunker` | Whole, fixed, or FastCDC with a closed profile and its sizes |
| `compression` | Encoding of the transferred bytes themselves |
| `total_size`, `chunks` | Derived total, ordered digest and size list |
| `created_at_unix`, `expires_at_unix` | Creation, and an optional expiry |

New large blobs should use BLAKE3-256, because its tree hashing is
parallel by construction where a single SHA-256 stream isn't. SHA-256
stays available for content an existing vocabulary already addresses
that way, and a BLAKE3 manifest may record one additionally where a
remote-execution or content-addressed vocabulary needs it. A SHA-256
manifest may not carry a second SHA-256, and the interop digest is
never a route's object key.

Every construction path validates the whole thing. The total is derived
from the chunks in Rust and checked against them on the wire. A
repeated digest must always name the same size, no chunk is empty, the
chunk count is bounded, and each chunker judges its own list — only the
last fixed chunk may run short, only the last FastCDC chunk may fall
below the minimum, and a whole object's one chunk must be the object.

FastCDC names a profile beside its sizes, because sizes alone don't let
two senders produce the same chunk list. The algorithm revision, the
normalization level and the seed would stay out of the manifest, and
dedup would evaporate quietly whenever two machines disagreed. The
closed list holds one entry today, `fastcdc-2020-nc2-seed0`, and the
reader refuses another seed, another level, a private name or a missing
profile rather than carrying a variant it can't judge. The sizes stay
explicit, since a measurement may still choose them per payload class
and disagreement about them shouldn't hide inside a name. Nothing chunks
yet, so the name has no test vectors; the slice that implements chunking
owes those vectors before it produces a manifest, and a different
revision, level, seed or gear table gets a new variant afterwards.

An external approval carries `approval_ref`, an opaque reference to its
decision rather than the decision's text. The first cut carried a
bounded string, and that was the hole a cold review found: a caller
could put a private name in it, and the canonical bytes would carry
that name wherever the manifest went. Screening the string against
known names wasn't the fix worth having, because a screen only catches
the names somebody already listed, so the manifest admits no text to
screen. `ApprovalRef::for_record` keeps a domain-separated SHA-256 of
the exact record bytes the control plane holds, the wire accepts
exactly 64 lowercase hex characters, and a refusal doesn't echo the
input it refused into a log. Swapping one approval for another still
changes the manifest digest, while neither record's text is present.
Cited evidence can carry no expiry, which matters: a job-length life
on bytes a durable receipt cites would quietly shorten the record.

A reference isn't an authorization, and it isn't secrecy against a
determined guess either. This module can't know that a record exists,
that it approves this content, or that the sender hashed a real record
at all, and a hash can't hide a guessable record from someone who
guesses it exactly. Callers therefore hash the full record rather than
a bare label, and whatever moves bytes later has to resolve the
reference to a record it holds and check that record before the first
byte. No approval store exists yet, so that check belongs to the
connector slice rather than to a boolean invented here.

Two limits belong in the open. The module hashes no payload, since the
crate has no BLAKE3 dependency yet and choosing one belongs with the
hasher that walks real files in parallel; a connector must recompute
each digest and reject a mismatch before bytes enter a local store.
The manifest also isn't signed. `manifest_sha256` covers canonical
JSON in declaration order, which binds the classification as firmly as
the address, and an authenticated control plane has to carry that
digest before a receiver trusts a manifest it didn't create. Inventing
a signature field before any key exists would only look like security.

## Selection

`select_route` takes a manifest and caller-supplied facts, then returns
a route, its packaging, the refusals of every route judged before it,
and the remaining life. It reads no clock and probes nothing. Callers
build facts from configuration and probes, so those facts are claims,
and a connector still has to prove each one itself at both ends before
bytes move: both pinned device keys in a handshake, with the boundary
read from local enrollment and the grant checked as a record at the
sender rather than as a boolean, bucket authorization, encryption for
the receiver before an upload starts, and credentials scoped to one
transfer prefix. The selector deciding that a route may carry a payload
is never the proof that it safely can.

The order is fixed:

1. **The internal object store**, when both machines are internal, an
   owned bucket and connector exist, both identities may use it, and
   bucket-wide read fits the payload. It stops the coordinator being
   the shared bandwidth bottleneck, and it works while the receiver
   sleeps. Packaging is one whole bundle under its digest, because a
   modest request quota shouldn't be spent on thousands of small
   objects. Content expiring sooner than the store's shortest accepted
   life can't ride it, since the store would keep the bytes longer than
   the manifest allows.
2. **A direct pull on the local network**, when each machine pins the
   other's enrolled device key, the sender can record a grant for this
   receiver, manifest and deadline, the manifest fits the connector's
   object bound, and the receiver can dial the sender. Only the receiver
   knows its inventory, so it dials and pulls the chunks it lacks, while
   the sender listens for one grant. The first cut pointed that dial the
   wrong way and pinned one key. Both pins earn their place: the
   receiver won't tell an impostor what it holds, and nobody but the
   pinned receiver can spend the grant. Discovery only proposes
   addresses, the handshake decides identity, and serving any chunk by
   hash would turn leaked hashes into capabilities.
3. **Private Cloudflare R2 staging**, when the classification approved
   the content for an external service, the caller consented to the
   external route for this transfer, the sender can encrypt for the
   receiver before uploading, and credentials can scope to one random
   transfer prefix. A known receiver inventory stages one encrypted
   bundle of missing chunks; an unknown one stages the full bundle.

Classification is judged first, then the boundary, then expiry, and
only then any route's availability. Within a route the order is policy,
configuration, trust preconditions, size, then availability, and the
record carries the first reason. Each direct pin keeps its own name
there, and the direct bound shares `object-too-large` with the other
routes instead of accepting a manifest of any size. That order has
teeth. An internal-only payload with no bucket configured anywhere
still records `classification-forbids-external` for the external
route, not `not-configured`, because fixing the bucket must not read
as fixing the problem.

## No silent fallback, and no boundary crossing on failure

This is the clause the tests pin hardest. When the internal store is
unreachable and the direct path works, the selection names the direct
path and carries the store's refusal beside it. Callers must persist
those skipped refusals with the attempt's route, bytes and duration,
because a fallback nobody recorded is how broken discovery stays
hidden.

Crossing the boundary takes two separate yeses, and availability isn't
one of them. Internal-only content can't reach the external route
however broken the internal routes are, even when a caller consented,
and it can't ride a direct path to a trusted external machine either.
External-approved content still needs consent for this transfer, so a
sleeping laptop doesn't turn into an external upload for content
somebody approved in the abstract. Where consent exists, the skipped
refusals still say exactly what failed first.

A refusal here also isn't a job result. The donor command route stays
the caller's fallback where one exists, since a new bucket must not
become a queue dependency, and "no eligible route" names three
refusals rather than a red test.

## Later slices and probes

- A versioned bulk connector contract over a downstream subprocess,
  with parallel BLAKE3 hashing, verification before an atomic rename
  commits anything, per-object life from the manifest, and conditional
  create so racing publishers of one digest stay safe. A fetch failure
  is a refusal and then a fallback, never a test result.
- Internal deployment decisions the public tree can't make: whether an
  owned bucket exists with an accountable owner and budget, whether
  bucket-wide read fits candidate source, what the quotas admit at the
  real worker count, and separate lives for bundles, cited evidence
  and logs. Without ownership there is no first route to test.
- A direct transfer prototype measured on the real networks, beside an
  authenticated plain copy, with throughput, CPU use and dedup at
  whole-file, fixed and FastCDC granularity, with test vectors pinning
  `fastcdc-2020-nc2-seed0` before any sender produces a manifest. Its
  first implementation test should prove a lying caller can't widen a
  route, because the selector's facts are claims and enrollment plus the
  grant record aren't. Discovery has to be raced rather than assumed,
  since link-local multicast breaks in several ways that direct dialing
  doesn't.
- External staging with a private bucket, sender-side encryption,
  scoped temporary credentials, delete-after-download as an application
  protocol, and lifecycle rules only as a last backstop. No live
  behaviour here has been tested, including ranged downloads and actual
  lifecycle timing.
- Control-plane authentication of the manifest digest, the approval
  store that resolves an `approval_ref` to a record and checks it
  approves the content, and the attempt record that persists route,
  bytes, duration and refusals.

The module lives beside the store wire because CI evidence is the first
consumer in reach and the hub owns that connector boundary. If the donor
queue or the job farm adopts it, the module should move to a shared
crate first; neither should depend on the CI hub to move a bundle. The
Python edition gains no mirror of this module — its surface and the CLI
don't move — though its version copies ride the release as usual.
