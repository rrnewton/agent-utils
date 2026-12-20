# farmd image reconciliation: the digest spike, and the design it earns

Status: readiness probing is product code (farmd 0.39.0). The spike
below ran on 2026-12-20 in disposable stores. Reconciliation itself
isn't built, and the owner decisions at the end still gate it.

## Why this exists

A profile pins `name@sha256:<64 hex>` in the box's own worker config,
a submitter names only the profile, and the job path never pulls. That
property stays. What was missing is everything around it: nothing knew
whether a runner held the image, so a cold box claimed work and spent
an attempt learning what a background probe could have said for free,
and nothing could make a cold box warm except an operator with a
runbook.

Readiness came first because it needs no decision about pulling. The
reference worker probes each distinct runtime, store, and digest on a
background thread, advertises a cold profile as configured but not
ready, and the server skips it for claiming, reservation, and soak
reclaim while submit still queues the work. On the HTCondor side the
host launcher probes its own stores in parallel, writes `capacity/readiness.json` with a date per verdict
bound to a hash of what it judged, and the capacity cron republishes
`FarmReadyProfiles` beside the static tokens that job Requirements
already required. A stale, missing, or key-drifted verdict drops its profile alone
without vetoing the node, and the launcher judges the latest verdict
again before custody or reclaim. In both backends the
full fresh preflight still runs before a job, so an image deleted
between probe and spawn still fails by name. Steady-state absence
stopped costing attempts in both backends, and the reference gate
bounds a flip to one attempt, while HTCondor jobs already matched
when a digest closes each spend their start until an attempt-free
retry exists there. A legacy startd whose cron
publishes no readiness attribute at all keeps its old behavior until
it upgrades.

## The digest spike

The operations runbook recorded a trap that decided whether any
non-registry route could work: OCI `save`/`load` changed the manifest
digest in both trials while it preserved the config id, and saving by
digest made the remote load refuse outright. The spike set out to name
the mechanism rather than work around it. One tiny `FROM scratch` image
(a compiled guest plus its loader and libc, about 3.5 MB, nothing
pulled) travelled four routes into fresh Podman 5.8.5 stores, with a
loopback registry stub that serves only the canonical digest and
refuses tags, plus two tamper controls. The bar was stricter than
farmd's custody check: the landed `Digest` must equal the pin, because
the manifest producer fingerprints the observed digest, so a copy
that preserved only `RepoDigests` would run jobs while fingerprints
drifted per box.

Compression is the mechanism, and the trap isn't what it looked like.
The build store held uncompressed layers under one digest; every
export that compressed them — archive, OCI layout, and the registry
stub serving that layout — produced the same second digest, and an
uncompressed OCI layout reproduced the build digest exactly. A second
hop settled it: re-exporting the loaded image by archive or layout
kept the published digest, because its layers were already compressed.

| Route | Landed digest | Notes |
|---|---|---|
| Registry pull by digest | the pin | exact `RepoDigests`, runs `--pull=never` with the stub down |
| `save`/`load` archive | the pin | the earlier mismatch was the build-store digest, never the published one |
| OCI layout pull | the pin | lands as `docker.io/library/<name>`; a tag step gives it the configured name |
| Direct store copy | the build digest | no compression, so it preserves whatever the source held |

Both tamper cases refused and left the destination without the pin: a
flipped blob byte failed config digest verification, and a different
manifest under the pin failed manifest digest verification. Saving by
digest reference still refuses at load, which fits the mechanism,
since the exported manifest isn't the digest in the reference.

The rule that follows is short. **The pin has to be born where the image
is published, not where it's built.** Whoever publishes records the
digest the export produced, and every route after that — registry,
archive through a store plugin, OCI layout — preserves it exactly. A
peer copy would too, for whatever that's worth; peer-to-peer still
isn't worth the farm's first inbound listener on every runner, since
both backends already have a center and base images are operator-known
content named in config.

One naming step deserves its sentence. An OCI layout pull doesn't land
under the name a profile pins, so the configured reference didn't
resolve until a `podman tag` gave it that name, after which inspect and
`--pull=never` runs both worked. Tagging doesn't touch the manifest,
but any layout-based procedure has to include the step rather than let
an operator rediscover it. Layouts also couldn't be pulled by digest
reference in either spelling, so the layout's index is the naming
authority there, while the registry route asks by digest and the stub
log proved the client never fell back to a tag.

Not proven: Docker (absent here, no disposable store, still a fake-CLI
contract live), a multi-arch index (an index digest can't meet
`Digest == pin` once a platform resolves, which is a decision below),
a real registry with auth, and layer sizes where transfer cost matters.

## Background reconciliation, as designed

The constraints already exist in the containers plan, and they're the
right ones: configured digests from configured registries only,
credentials only in the runtime's auth store, a pull bounded in time
and bytes and placed outside the lease. Reconciliation is gentler than
pull-on-first-use because nothing is waiting on it, so it shouldn't
weaken any of them.

**One core, two drivers.** A `reconcile_once` pass takes a loaded config
and returns a typed report. A worker thread drives it where a worker
stands, and a one-shot CLI verb under a timer drives it on an HTCondor
execute box, which has no standing worker. Sharing the core keeps the
two from drifting into different policies.

**Configured digests only, and only some of those.** The work list comes
from the worker config and nowhere else, deduplicated by the readiness
probe key, and no job, advertisement, or server verb can add to it. A
pin with no registry host, a host the operator didn't configure, a
non-Podman profile, or a store farmd doesn't own each get named as
skipped rather than attempted. That last rule has teeth and should be
said plainly: as designed, reconciliation does nothing for a profile
whose `storage_root` is an ordinary directory, which is probably every
profile running today, unless the owner takes the interim bound below.

**Admission before transfer.** The image-GC contract's `admit_pull`
already refuses over the high threshold while warm starts refuse for
none of it, and the pull should hold that borrow until the digest is
recorded. Size stays undeclared in the first slice, since learning it
means trusting a manifest farmd fetched, and the dedicated filesystem
contains the `ENOSPC`. `TMPDIR` has to live on that same filesystem,
because Podman stages downloads in `/var/tmp` by default; without that,
the bound contains the unpacked store while the transfer fills a disk
farmd doesn't own. Calling `admit_pull` as the types stand means
implementing the runtime adapter first, so extracting admission so it
needs no inventory is worth doing deliberately rather than building
eviction to earn a pull.

**The pull belongs to the executor.** It's the one place that knows how
to address a store: endpoint pinning, ambient-service refusal, isolated
roots, capped output, and a process-group kill on timeout. Bounds to
start with: one pull at a time, a configurable deadline with a
600-second default, internal retries turned down so farmd's backoff is
the only authority, explicit `--tls-verify=true` so an insecure entry
in `registries.conf` can't answer for it, and no slot, lease,
accounting, or job cgroup anywhere near it. Unpacking is real CPU on a
box that may be serving its owner, so on a governed worker the pass
runs only at a governor level that permits it. Where a registry isn't
reachable, the fallback is the host-store plugin carrying an archive or
layout object — the spike says either preserves the published digest —
with each runner fetching under its own host identity. That needs a new
sealed constructor beside the declared-output one, with its own proof.

**Credentials stay the runtime's.** No `--creds`, nothing in records,
argv, logs, or environment. Podman's default auth file sits under
`$XDG_RUNTIME_DIR` and won't survive a donor reboot, so config may name
an absolute auth file whose mode farmd checks and whose content it
never reads.

**Backoff is per digest, and readiness stays the judge.** One bad digest
shouldn't slow the others, and Podman stderr isn't a stable interface,
so the classes stay coarse: refusals farmd named itself wait for a long
interval, auth and not-found wait longer, everything else backs off
from about a minute to about an hour, and a digest mismatch after a
pull doesn't retry until restart. A successful pull still doesn't mark
a profile ready. The pass re-inspects through the readiness probe,
additionally requires `Digest == pin`, and then lets the next probe
round decide for itself, refresh of the startup-only manifest claim
included. That keeps one authority for "can this profile run."

**Doctor explains, health counts.** Doctor pulls nothing and starts no
container, and that survives this feature; it can gain a line per
profile naming the last reconciliation outcome and the next retry.
Health carries no paths and runs no subprocess, so the pass publishes a
bounded state file with closed codes, counts, and a timestamp, and a
missing image alone doesn't degrade health. Recorded digests need a home
in the same slice even if nothing collects yet, because a runtime-wide
listing later can't tell farmd's images from the operator's.

## Decisions for the owner

1. Does farmd pull at all, and is a dedicated cache filesystem a
   precondition? Strictly following the GC plan leaves most current
   profiles with nothing; the interim is a free-space floor, which is a
   bound made of arithmetic.
2. Which registry or store holds images, who builds and publishes them,
   and where does the pin get recorded? The spike's rule needs that
   pipeline to exist.
3. Quota, maximum age, and whether configured images are operator-pinned
   or merely kept young by use, since a configured digest that gets
   collected will simply be pulled again.
4. When may a donor pull — governor level, veto behavior, and bandwidth,
   given Podman limits no transfer rate — and which side pulls on
   HTCondor boxes if the scheduler owns eviction there?
5. Are index digests refused by name? Requiring `Digest == pin` does
   that, and it's a visible config rule.

The sequence I'd take is short: the spike's done, so land the recording
and published-state plumbing with pulling still off, then the executor
pull behind an explicit config opt-in. Eviction follows once there's
something farmd recorded to collect.
