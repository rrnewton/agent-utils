---
title: 'deterministic-resource-provisioning: grant or refuse disk and memory by ledger, with no agent on the critical path'
status: open
priority: 1
issue_type: feature
assignee: wrkbox
labels:
- wrkslots
- gate
created_at: 2026-12-12T00:00:00+00:00
updated_at: 2026-12-12T00:00:00+00:00
---

# Description

Provisioning a lane today can pass through an agent-run admission step: an
agent reads a declaration, checks numbers by hand, and says yes or no. The
measurements that motivate this issue, stated generically, are an agent-run
admission median of 2.7 minutes and p99 of 34 minutes, re-cut loops in which
27% did not pass, a coordinator go-ahead p99 of 3.5 hours, and a close-out
p99 of 4.3 hours. The denominator and producing command for those figures are
not recorded here, so they are motivation, not a baseline; shadow mode below
must re-measure with both.

The owner direction is deterministic infrastructure in the style of a
cluster scheduler, never an agent reviewing forms. Disk and memory matter
most; CPU shares fairly. A request names a declared profile, and a program
answers grant, queue, or refuse, with the numbers, in seconds or less. No
agent turn is on the critical path, and every refusal fails closed by name.

There is no single ledger to extend trivially. The gate domain reserves a
shared-slot count and exclusivity under one lock, but checks memory outside
that lock and records no reservation. Dagrun can reserve memory bytes or
exact cores, but only when a caller opts in, and validation does not opt in.
Wrkslots has sparse image ceilings, optional qgroup quotas, create-time disk
floors, and optional systemd slice limits; none sums commitments across
lanes or projects, build caches sit outside the slot ceilings, and the
#2940 scratch-ttl-reservations tool is not integrated. A sum of sparse caps
is not a reservation, and a systemd `MemoryMax` is a ceiling, not a
guarantee.

# Design

The full design is
`ai_docs/plans/2026-12-12-deterministic-resource-provisioning.md`. In short:

- **A separate scheduler with borrowed authorities.** The ledger has its own
  pinned state root and lock — sharing the gate's `admission.lock` would buy
  contention and no needed atomicity, since the unlaned partition keeps gate
  count out of lane decisions, and a shared root would be stranded by gate
  admission-dir migration. The gate keeps count and exclusivity; #2814
  wrkslots-image-reservations keeps each image, with its own admission lock,
  sidecars, unnamed and deleting qgroups, and metadata reserve. One JSON file
  per request and per grant, terminal records archived out of the live scan,
  no SQLite, and a single host-installed ledger command as the only writer.
- **Disk grants commit through #2814 wrkslots-image-reservations tokens.** One
  pool per image, projects mapped to pools by role, encumbrances imported as
  snapshots, and a committing state that counts its bytes while tokens are
  acquired outside the ledger lock. An answered grant already owns its
  sidecars; a token refusal returns the request to queued with the authoritative
  snapshot. Release completes only on qgroup-gone-or-zero proof, and extent
  attestation runs uncached under the image lock at commit.
- **Requests queue, grants hold.** New lane, runtime restart, disk delta
  (evidence beyond allowance included), run, scratch, and shared-cache requests
  share one queue and contend only where enforced pools overlap; legacy import
  writes grants at face value and never queues. Declared profiles, atomic vector
  fit, and a memory headroom condition that subtracts reserved-but-unallocated
  bytes, the unused unlaned reserve, and a configured floor.
- **No side effect without a claim.** Compare-and-swap, fencing generation, and
  a fsynced write-ahead intent precede every subvolume, scope, and deletion, one
  incarnation id shared with the #2814 wrkslots-image-reservations sidecar and
  launch record. Launching runtime is adopted or disproven, never expired back
  into the sum; runtime granted with a lane is held through lengthy provisioning.
- **Fairness decided before priority.** Protection is computed first, by sequence
  number, as a pairwise pool-disjoint set, and restrains every other request
  whatever its tier credit — budget surplus, headroom surplus, and owner quota.
  Quota-blocked, paused-pool, over-budget, and blocked-by-permanent requests are
  never protected; queued requests carry a renewable lease so abandonment
  expires. Liveness assumptions, headroom and never-reclaimable bytes included,
  are stated rather than promised away.
- **Enforcement is borrowed, and unlaned work has a slice.** Per-lane systemd
  caps split into harness and work children summing below the grant, so an OOM
  kills the offending run scope rather than the harness; grantless sanctioned
  work, unslotted and headless launches included, runs under a canonical unlaned
  slice capped at the reserve. CPU is fair shares. Evidence is a bounded
  component plus an unsold reserve. Version fences encode stage — shadow,
  `memory`, then `memory+disk` per project — with old clients refusing the whole
  surface at first enforcement, and running, queued, deferred, rerun, nested, and
  env-overridden cases specified.
- **Shadow tracks reality.** Each decision records the counterfactual, then
  force-records actual occupancy even over budget. Hooks are bounded and fail
  open in shadow only; exit criteria require contention, lifecycle, independent
  inventory, meaningful samples, and a defined delay bar, with sampler limits
  stated. Reconciliation and runtime lifecycle land before enforcement, and caps
  touch no real lane before shadow exit.

No code accompanies this revision because the amendments get a cold delta review
next. That review, not a missing measurement, gates the ledger core: unknown
sizes do not block a config-driven scheduler, unrun disk probes do not block
opaque pool eligibility, and unproven fences block integration rather than
arithmetic. Slice 0 measurement and probes should proceed now; shadow hooks and
enforcement stay withheld until their named inputs exist.

# Acceptance Criteria

- A request for a declared profile returns GRANT, QUEUE, or REFUSE with
  per-pool numbers and no agent turn; two concurrent requests that cannot
  both fit produce exactly one grant, proven under concurrent processes.
- No new enforced grant makes a pool exceed sellable at commit — disk judged
  in the #2814 wrkslots-image-reservations token sum including encumbrances,
  memory including the unlaned reserve — including after a crash at any
  transition and after a reboot; a legacy, shrunk, or drifted over-budget pool
  grants nothing new until it drains.
- A request larger than any pool or quota refuses by name; an unusable
  grant record, unknown profile, malformed pool config, or protocol mismatch
  fails closed by name; nothing admits with a warning.
- Fairness tests show a fresh urgent request cannot spend a protected
  request's budget, headroom, or quota surplus, quota-plus-budget and
  paused-pool requests are never protected, a stuck pool blocks no disjoint
  pool, an unrenewed queue lease expires, and a quota-blocked owner does not
  block other owners.
- Recovery tests show no scope or subvolume exists without a prior claimed
  intent, a crash after scope creation adopts or holds rather than re-sells,
  and disk counts until qgroup-gone-or-zero release proof.
- An expired, orphaned, or unverifiable disk grant is reported and stops
  new admissions against itself; no test or code path auto-deletes its
  storage. Reclaim follows the written custody-safe order and stops at a
  named target.
- At each encoded stage, an old gate checkout and an old wrkslots refuse
  fresh, rerun, and nested starts rather than bypass, proven with old-reader
  fixtures; queued and deferred tickets are drained before the key is set;
  with it absent, behaviour is exactly today's.
- Shadow mode runs at least a week, meets the plan's exit criteria with
  denominators recorded, and its report names every disagreement with the
  current admission before enforcement is enabled for any pool.
- A lane that writes past its disk quota or memory maximum fails inside its
  own grant while a concurrent lane proceeds, once the #2814
  wrkslots-image-reservations substrate proofs have passed for that pool.

# Notes

Owner direction recorded 2026-12-12. Related: #2814
wrkslots-image-reservations (the disk substrate and its probe milestones;
this issue consumes it and must not duplicate it), #2940
scratch-ttl-reservations (TTL scratch subvolumes, to draw on a ledger pool),
#1293 wrkslots-ttl-escalation-teardown (rescue-first teardown, a reclaim
rung), #2790 wrkslots-shared-nested-host-slot-owner (lanes nested under one
shared slot have no per-lane bound until they hold grants of their own).
Research for the design covered the gate and dagrun admission domains, the
wrkslots slot and slice mechanisms and lane start path, and disk and memory
enforcement substrates; the plan cites the code each claim rests on.

Slice 0 status, 2026-12-12: read-only sampler added and fence and memory
probes recorded in
`ai_docs/reports/measurements/2026-12-12-resource-provisioning-slice0-probes.md`
— fresh old readers refuse (the gate error does not name the key; loaded
waiters, pre-blackout gates, `HOME`/environment overrides, and an external
cache daemon remain holes), core memory mechanisms verified with an overhead
margin now required inside the work slice too, sampler trial shape only.
Remaining: #2814 wrkslots-image-reservations M0 under an owner root word,
60-second sampler collection, manager restart, fence drain exercise, owner
sizes.
