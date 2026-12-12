---
title: 'nightly-timeout-notifier: a timed-out scheduled full-contract run says so instead of staying silent'
status: open
priority: 1
issue_type: bug
external_ref: gh-134
created_at: 2026-11-15T17:47:04.000000000+00:00
updated_at: 2026-11-15T17:47:04.000000000+00:00
---

# Description

The scheduled full-contract job in .github/workflows/nightly-all.yml has had no successful run in its last 10 scheduled runs (2026-11-06 to 2026-11-15): three contract failures, then cancellations as the contract step reached the job's 90-minute timeout (most recently run 43711510791 on 2026-11-15, contract step 89 minutes). Because the notifier step is gated on failure(), timeout cancellations never comment on the tracking issue, so the loudest failure mode is now the silent one. Which validate steps failed on the finishing red runs still needs log-level attribution.

# Design

Decide the contract's size budget explicitly (shard the job, or raise/split the timeout with the reasoning recorded) and make the notifier also fire on cancellation of a scheduled run, naming timeout vs failure distinctly.

# Acceptance Criteria

- A scheduled run completes green inside its budget, or fails with named steps.
- A timeout/cancelled scheduled run produces an issue comment saying it timed out.
- No silent scheduled red nights.

# Notes

[watermelon-full-preview] Filed from GitHub #134 nightly-timeout-notifier (https://github.com/rrnewton/agent-utils/issues/134) during Request 098 triage. The GitHub issue is the auto-created series tracker; keep it open while nightly is red.

Measured 2026-12-11 ET from scheduled run 48874233890 on `27fda0430`.
Setup took 78 seconds. The contract step was cancelled at the 90-minute job
timeout. Of 391 DAG steps, 108 started, 104 finished, 32 failed, 4 were
running, and 283 never launched. Finished step time summed to 19,219 seconds
on a four-CPU hosted runner. This is not one hang or one serial step.

Slow finished work included `rust.agentctl.test` at 1,173 seconds,
`repository.build.rust-launchers` at 868, a browser residency check at 745,
Rust adapter and release builds at 644 and 639, and lifecycle namespace
shards at 481 to 641 seconds each. At cancellation, three agentctl cross
differentials and one browser check were running. Adapter caches also built
with no key because offline Cargo metadata failed, but caching alone cannot
close a gap of this size.

The notifier slice moves notification to a separate job. It runs only for a
scheduled failure or cancellation, keeps the one open nightly issue, and
names a timeout from the finished job's measured duration.

Measured sharding plan, before any timeout change:

1. Add an explicit validation group selection to `scripts/validate.py`,
   reusing the existing group labels and selected graph. Unknown groups
   refuse. An inventory test proves the nightly matrix covers every group
   exactly once as owned work; shared dependencies may repeat.
2. Start with eight hosted jobs: hygiene/docs/packages; Python components;
   Python lifecycle; Rust workspace; cross; timeline browser; vibe-talk
   builds and unit work; vibe-talk page and browser work. Keep the same
   setup and partial-coverage declarations in each job.
3. The coordinator authorizes one manual dispatch to measure each job.
   Rebalance by measured job time, not step count. Split browser or lifecycle
   work further only if a job still approaches its budget.
4. Fix or attribute the 32 hosted failures already visible before
   cancellation. Sharding can expose the rest; it cannot make those green.
5. Keep the nightly issue open until a scheduled run is observed green.

[spacecraft-preview] Notifier slice and measurement, 2026-12-11 ET.

Matrix slice, 2026-12-11 ET: `validate.py --groups` selects explicit groups
with dependencies and refuses unknown names. Explicit cross also owns its
component-only differentials. A group run never records a local validate pass.
Nightly now has eight fail-fast-off jobs: hygiene/docs/packages, Python,
namespace, Rust, workspace, cross, timeline, and vibe-talk. A contract test
proves their union is the whole DAG. Vibe-talk page is a subset of vibe-talk,
so it is not duplicated as a ninth job. Shared dependencies and overlapping
selection triggers may repeat. No dispatch has measured these jobs yet, the
90-minute limit is unchanged, and nightly is not green.

Hosted-red slice, 2026-12-12 ET: the duplicated clippy allow, multicall
`sleep` basename, and nested-dagrun hosted flag are fixed. Two Cargo 1.100
layout reds stay open with the gate/launcher owner: untaggable target rebuild
and prune target discovery. Both pass on the local toolchain, and Rust 1.99
still shows `debug/.fingerprint`. Hosted green still needs a Cargo 1.100
layout probe; these are not blind-fixed.
