---
title: 'htcondor-standing-pool: generated templates, classification, launcher quotas, readiness'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T22:45:00Z
updated_at: 2026-12-16T22:45:00Z
---

# Description

[galaxy_preview_int] The pool proofs ran the shape a standing farmd pool
needs, but they ran it in scratch scripts. Nothing in product code
generated a partitionable slot, bound a node token to its own names,
kept a fixed port out of the ephemeral range, or decided what content a
box may receive, and the shipped demo still advertises a slot with no
absolute disk. Two defects fell out of those runs as well: a shared port
that couldn't bind left a node advertised without `MyAddress` while
`queue` called it claimable, and a backfill shadow could win the free
capacity in the operator view and promise the host twice.

This slice productizes the configuration without deploying anything. One
strict inventory generates the backend list, the `ALLOW_*` lists,
`COLLECTOR_REQUIREMENTS`, and the token script, because lists kept apart
drift and a drifted list is a node that advertises where nobody accepts
it. Admission moves before matching, since ads update slowly and a
wrapper refusal burns one of the job's attempts.

# Design

- **Classification is bilateral and fail-closed.** A job declares
  `internal-only` or `external-approved` with an opaque approval
  reference, a worker declares `internal` or `approved-only`, and the
  boundary sits in `Requirements` and `START`, never in `Rank`, with the
  wrapper rechecking as a drift backstop. HTCondor refuses undecided
  before the record and before the schedd. A reference worker with no
  tier takes only undecided work, and both fields skip serializing when
  absent, so a legacy farm stays byte-identical and an older peer refuses
  a classified body rather than ignoring it.
- **Slots carve mixed shapes.** Partitionable primary and backfill slots
  take absolute CPU, memory, and disk from the worker config, with
  `CLAIM_PARTITIONABLE_LEFTOVERS`, explicit memory quantization, backfill
  preemption on `ResourceConflict`, and a bounded vacate time on backfill
  jobs. An eviction spends an attempt, and the guide says so.
- **Identity binds at the collector.** One scoped token per node, keyless
  execute nodes, family and match passwords for daemon traffic, and
  `COLLECTOR_REQUIREMENTS` judging identity plus name without `MyType`,
  with `IGNORE_INVALIDATE` on. Fixed shared ports must sit outside the
  ephemeral range, and classic CCB carries the reversals.
- **The launcher holds the host envelope.** HTCondor's bookkeeping isn't
  a quota, so the host socket bounds one attempt per scratch, the slots
  in flight, and aggregate declared CPU, memory, and disk, then runs the
  wrapper under the job's own bound. Podman work only, because a host job
  shares the PID namespace where a daemon's environ carries the family
  secret.
- **Readiness means usable.** A claimable node has a CCB address, a
  partitionable slot, and a tier; `queue` names the rest and `pool-check`
  gives the reasons. Submit fit ignores readiness on purpose, since a
  port that hasn't bound may bind in seconds.

The foreground governor ramp and governed cgroup execution stay refused
by name. The capacity cron and the staleness bound in `START` are the
honest partial: veto and envelope admission before matching, with no
claim about presence ramping. No object-store plugin is configured
either, because bucket ownership and consent are open decisions and a
fake adapter would only look like progress; the host-store plugin seam
is where one belongs, and job-supplied transfer plugins stay disabled.

# Acceptance Criteria

- Undecided HTCondor work refuses with no record and no schedd job, an
  approved-only ad can't fit internal work, the submit file carries the
  tier in `Requirements`, and a box that changed tier after matching runs
  nothing.
- The generated pool binds each token to its own names, keeps ports fixed
  and below the ephemeral range, provisions absolute disk, and refuses
  a tierless, governed, host-profile, or zero-disk box before printing.
- The launcher refuses work outside its root, a duplicate scratch without
  touching the live attempt's files, and declarations past the envelope,
  while work that fits beside a running job runs.
- A node without a CCB address is named not-ready and never claimable, and
  a backfill shadow doesn't win the free capacity.
- Nothing standing starts and no default switches. The generated whole ran
  as a disposable loopback pool, recorded in
  ai_docs/reports/measurements/2026-12-16-htcondor-generated-pool/;
  cross-host routes, tunnels, clock skew, and load remain unproven.
