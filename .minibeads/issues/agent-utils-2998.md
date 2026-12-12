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

- **One ledger, in the gate admission root.** Grants live beside the gate
  queue and runs, under the same `admission.lock`, one JSON file per grant
  in their own `grants/` directory. No second ledger, and no SQLite: every
  transition is one record, all writers already serialize on the flock, and
  a database adds schema skew across checkouts without buying a transaction
  the design needs. A single host-installed ledger command is the only
  writer of `grants/`; per-checkout clients speak a versioned request
  protocol to it.
- **Declared profiles, atomic vector fit.** A new lane requests disk (per
  pool, caches included) and memory together, in-lock, against pool budgets
  minus floors minus existing grants, plus a separately named physical
  headroom condition. The answer is GRANT, QUEUE, or REFUSE, always with
  requested, granted, free, and blocking numbers. A request that can never
  fit refuses; it never admits with a warning.
- **Two lifetimes in one grant.** The disk component is persistent and is
  never auto-deleted; the runtime (memory and CPU shares) component is
  boot-scoped, released when the lane scope is proven gone, and re-admitted
  on restart or after reboot. Grants therefore do not simply expire with a
  lane unit.
- **Enforcement is borrowed, not reinvented.** Disk enforcement is
  #2814 wrkslots-image-reservations: a budget-sized, fully allocated,
  `nodiscard` image with quotas at creation. Before its probes pass, disk
  arithmetic is shadow-only and claims nothing physical. Memory is a
  per-lane systemd `MemoryMax` with swap at zero and the sum of admitted
  maxima at most the RAM budget, so the ceiling sum is the guarantee. CPU
  is fair shares by weight, not an admission dimension. Evidence draws on
  its own small quota, excluded from the lane by rule but never unbounded.
- **Fairness is bounded and stated.** Priority tiers are time credits, so
  age always eventually wins; backfill is allowed only until a blocked
  request ages into protection; per-owner quotas cap any one owner; a
  quota-blocked request never blocks others.
- **Shadow first.** Version zero evaluates every real create, start, and
  gate decision beside the current admission for at least a week, changes
  nothing, and must meet written exit criteria before any enforcement.

No code accompanies the design. The blockers are named in the plan: profile
and pool sizes need measured peaks that do not exist yet, the disk substrate
probes in #2814 wrkslots-image-reservations have not run, the version fence
needs old-client experiments on each surface, and the start-path hooks span
wrkslots, agentctl, and the gate, whose ownership split needs the probe
results. A pure scheduler written before those answers would be speculative
enforcement with invented inputs.

# Acceptance Criteria

- A request for a declared profile returns GRANT, QUEUE, or REFUSE with
  per-pool numbers and no agent turn; two concurrent requests that cannot
  both fit produce exactly one grant, proven under concurrent processes.
- The sum of granted disk per pool never exceeds the pool budget, and the
  sum of admitted memory maxima never exceeds the RAM budget, including
  after a crash at any transition and after a reboot.
- A request larger than any pool or quota refuses by name; an unusable
  grant record, unknown profile, malformed pool config, or protocol mismatch
  fails closed by name; nothing admits with a warning.
- Fairness tests show an aged blocked request cannot be starved by later
  small or higher-tier requests, backfill uses only unprotected surplus, and
  a quota-blocked owner does not block other owners.
- An expired, orphaned, or unverifiable disk grant is reported and stops
  new admissions against itself; no test or code path auto-deletes its
  storage. Reclaim follows the written custody-safe order and stops at a
  named target.
- With the version fence set, an old gate checkout and an old wrkslots
  refuse rather than bypass, proven with old-reader fixtures; with it
  absent, behaviour is exactly today's.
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
