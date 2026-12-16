---
title: 'distributed-dag-partitioning: declare and measure before partitioning'
status: open
priority: 2
issue_type: feature
labels:
- farmd
- dagrun
created_at: 2026-12-16T12:00:00Z
updated_at: 2026-12-16T12:00:00Z
---

# Description

Lane 1 of distributed dagrun, declaration and measurement only. Our own
validation graph is the first consumer: 163 steps write shared trees,
most importantly one `rs/target/validation-tests` that every Rust suite
shares under a resource cap, so its artifacts aren't separable edges
yet. Declaring that tree as a published artifact would make a
partitioner optimise a fiction, because consumers need the source and
their own build far more than a neighbour's test binaries.

The slice therefore creates a bounded boundary at the three Rust adapter
producers. Each exports only its executables and a manifest naming the
adapter cache key per spec, sizes and hashes; consumers restore a matching bundle
or fall back to their cache or Cargo. Real runs at `cd6f8ccce473`,
before the version-2 manifest, measured 43,401,853,
14,559,990 and 19,023,639 bytes across 25 consumer edges, against private
Cargo trees of 477,142,085, 207,317,811 and 278,959,337 bytes. Dagrun
carries those sizes as `measured_bytes` in both editions. Farmd attempt
records also carry typed run, collection and artifact bytes beside the
setup phases, and old records still read.

Consumer-a's graph adds shape evidence: 277 nodes, 1,175 edges, and wall
time for 173 nodes totalling 12,169.7 seconds, with a 1,458.6-second
critical-path lower bound. CPU, memory, and 104 node walls aren't measured,
and fan-out to 235 dependents shows most edges aren't artifact transfers.

# Acceptance Criteria

- [x] Typed timings round-trip through report and record.
- [x] Separable validation artifacts declare size and hash.
- [ ] An offline partitioner beats one fused job on recorded curves.
