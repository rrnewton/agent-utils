# The pin set: what a tree asks for, hashed

Design for #3149 validate-pin-set-design, beside
[the spool and typed request](2026-12-16-validate-spool-typed-request.md).
Nothing here is built, and no snapshot, provisioner, or live job comes with
it. Disk sat below the gate floor when this was written, which is why the
journal peaks slice waits and this one doesn't need a build.

A worker with no network can only run a tree whose dependencies it already
holds. The pin set is how it knows, before a lease moves, whether it holds
them. The translator leaves `pin_set_sha256` null today because inventing one
from a checkout that's since moved would look like evidence and be none.

## Who computes it, and from what

The pin set comes from the bundle's tree, never from a lane's working
checkout. Three places compute it and they have to agree:

1. The sampler computes it from the bundle it built, as a routing hint.
2. The wrapper recomputes it from the leased tree before selecting a
   snapshot, on the same terms as the structured plan. A disagreement is a
   bug rather than a mode, and the job gives back without starting.
3. The provisioner computes it from the tree it's provisioning for, and the
   snapshot manifest carries it.

That ordering matters. A hint that nobody verifies is a claim, and a claim
about dependencies is exactly what an offline job can't afford to trust.

## The hash

The encoding is length-prefixed binary under a schema domain, following
`rs/farmd/src/manifest.rs`, where the reasoning already exists: JSON field
order, escaping, and number spelling are serializer choices, and a cache key
shouldn't change when a serializer does. Records may be stored as JSON, then
validated and re-encoded to be hashed.

Each pin contributes a name and a SHA-256 of its content. Version strings
don't appear, because two tarballs can share a version and a lockfile can be
edited without one moving.

| Pin | Content hashed | Why |
|---|---|---|
| `rs-cargo-lock` | `rs/Cargo.lock` | Every Rust consumer in the workspace |
| `vibe-talk-cargo-lock` | `vibe-talk/Cargo.lock` | The second workspace, separately locked |
| `timeline-package` | `py/tests/js/browser/package.json` | Pins `@playwright/test` exactly, with no lockfile |
| `contract-package` | `vibe-talk/contract/package.json` | The contract tools |
| `contract-lock` | `vibe-talk/contract/package-lock.json` | What `npm ci` will actually fetch |
| `python-tools` | `validation/python-tools.txt` | The tooling versions the tree names (#3251, schema v2) |
| `node` | Version and both archive hashes from `scripts/provision-node22` | The script is the pin; the archive decides |
| `chromium-npm` | Revision the npm Playwright names | A browser build, not a package version |
| `chromium-python` | Revision the pinned Python Playwright names | The tree names that version now |

A missing file is a refusal rather than a shorter list. A tree that deleted
a lockfile asks for something different, and hashing what's left would give
two different trees one pin set by accident.

## What isn't in it

**Compilers belong to the image; Python packages no longer do.** There's no
rust-toolchain file, and `rust-version = "1.85"` is a floor rather than a
pin, so the compiler a job gets is whatever the image carries. Python
packages used to work the same way, but #3251 gave the tree a constraints
file naming exact versions, transitive ones included, and schema v2 hashes
it. A provisioner therefore installs from that file rather than trusting
whatever the image happened to carry, while the interpreter itself stays an
image property. The receipt records the versions either way, since a reader
comparing an OOM shouldn't have to guess.

**Platform comes from the profile.** Node pins both architectures in one
script, so the pin set can stay platform-neutral while the snapshot it
selects isn't. The channel index maps a pin set and a platform to one digest.

**The graph isn't a pin.** Steps, caps, and selection ride in the structured
plan, which the worker recomputes. Folding them in here would make every
graph edit a snapshot refresh.

## Snapshots accumulate, and eviction needs permission

A worker with one snapshot per channel can ping-pong: a dependency bump and
the trailing work behind it refresh each other's snapshot away indefinitely.
Snapshots are therefore immutable and content-addressed, one directory per
digest, each self-contained for its pin set. Publishing writes a new
directory atomically without touching any digest a queued job selected, and a
rebuild of the same pins producing different bytes is a new channel or a
cohort decision, never a silent replacement.

Retention has a byte bound, and the coordinator grants each eviction because
the evidence behind it doesn't live on the worker. The queue, the held
requests, and the cohort record sit with the coordinator, so a worker can't
know on its own whether a digest is still collecting pairs. It prunes
least-recently-used among digests that are both released and locally
uncloned, and nothing else. No answer, a stale answer, or a cohort the
coordinator can't vouch for means it prunes nothing and stops claiming pin
sets it doesn't hold.

A miss isn't a red. The payload never started and no attempt is spent, so the
sampler holds the request and the pin-miss becomes a drop only when the
cohort's rules say it has waited long enough, counted in its stratum when it
does. Provisioning runs in a separate networked process that verifies hashes
by doing the work — fetching both Cargo workspaces locked, running both npm
installs in scratch, installing Chromium through both Playwrights — because
an npm cache assembled from tarballs doesn't hold the metadata an offline
install asks for.

## Where it surfaces

- The typed request carries `pin_set_sha256` as a hint, and a held digest is
  a preference only inside balanced assignment. A preference that could
  steer trees to the worker holding their pins would break the claim it sits
  under.
- The advertisement carries the channel beside the digests a worker holds. A
  pin set nobody holds yet still has to match somewhere before anything can
  trigger its provisioning, so a held digest can't be a requirement.
- The receipt records the pin-set hash, snapshot channel and digest, image
  digest, and toolchain versions. A later forensic pass should be able to
  find every receipt that relied on a bad snapshot.
- Seeded faults rerun on a new digest before counting uses it, and pairs get
  reported per snapshot. A new digest under the same image and profile isn't
  a new cohort, precisely because the digest sits outside the fingerprint.

## Open questions

- How often do pin sets actually change? Spool entries beside a week of trees
  answer that, and the answer sizes the store's byte bound.
- Does the timeline suite want a lockfile? It pins one dependency exactly and
  Playwright pins its own, so today's shape may be honest, but the pin set is
  the first consumer that would notice if it stopped being.
- Who runs the provisioner, and on what network posture? The design doesn't
  need the answer, but nobody should build snapshots before it exists.
