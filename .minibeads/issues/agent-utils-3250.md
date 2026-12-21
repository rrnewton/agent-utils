---
title: 'hosted-validate-sharding: a full hosted graph finishes by exact steps'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-21T09:30:00+00:00
updated_at: 2026-12-21T09:30:00+00:00
---

# Description

[galaxy-preview mu-debloat] Hosted run 50750250266 gave the full graph
four CPUs, unboxed, for 90 minutes. It started only 63 of 409 steps:
32 passed, 27 failed, and four were still running when GitHub cancelled
it. Rust launchers took 1233s, agentctl's Python Rust build 970s, the
vibe release 861s, and lifecycle namespace shards 739–948s. A longer
ceiling isn't an honest design when 85% of the graph wasn't reached.

Ordinary scoped pull requests don't need this machinery. Workflow edits,
global changes, pushes that select broadly, and dispatches do, and the
nightly partition in the stack already proves exact `--steps` with
dependencies. This issue generalizes that partition; it doesn't ride
along with Series B or slow its sole gate.

# Design

The plan job emits validate's JSON once. Below a measured work budget,
one job runs the selected graph exactly as today. Above it, a
partitioner assigns every named step once, closes each shard over its
`after` and artifact dependencies, and names repeated dependencies in
the matrix receipt. Unknown phases, graph drift, duplicate steps, or
malformed resources refuse the plan rather than dropping work.

Namespaces alone can't balance the shards, because vibe-talk holds 247
steps while a few Rust and lifecycle steps dominate CPU. The first
partition uses recorded step CPU and wall weights when they exist, a
conservative namespace default when they don't, and longest-processing-
time assignment under dependency and browser constraints. It targets
about 25 minutes of predicted work per hosted shard with a 45-minute
job ceiling, and it caps shard count so setup and repeated cold builds
don't become the work. The 63-step run supplies hosted weights for the
expensive head; ledger timings supply the tail, scaled by the ratio
observed on steps both sources measured.

Shared builds need explicit treatment. The receipt counts repeated
dependency seconds, and the partitioner keeps consumers of an expensive
build together when that keeps shards within budget. It doesn't restore
a cache in the first slice: correctness comes from each shard rebuilding
its closure, and any later artifact sharing needs a content key plus a
cold nightly exclusion.

Every shard uploads its evidence directory even on failure or timeout,
including plan, records, case timings, and browser artifacts when
relevant. A dependent summary job downloads all artifacts and refuses
unless named steps union exactly to the original plan, repeated steps
are only declared dependencies, and every shard has a terminal or
explicitly missing record. It reports reds by component, slowest steps,
predicted versus actual shard walls, and setup time separately. A
cancelled shard still speaks through its partial evidence; no summary
turns missing evidence green.

# Acceptance Criteria

- A broad hosted run reaches every named step, with each shard inside
  its ceiling and the summary proving exact coverage from artifacts.
- A scoped pull request below budget keeps one validate job and doesn't
  pay matrix setup.
- Repeated dependencies and their measured cost are named; no cached
  artifact can stand in for a step in the first slice.
- Timeout, cancellation, and missing artifact cases fail the summary
  with the affected steps named.
