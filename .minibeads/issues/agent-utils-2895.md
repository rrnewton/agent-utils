---
title: 'hosted-recovery-gate: hosted CI provides a green recovery gate'
status: open
priority: 2
issue_type: task
external_ref: gh-336
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-21T06:15:00+00:00
---

# Description

Filed from GitHub #336 (the owner, open). Hosted CI cannot provide a green recovery gate: Python 3.10 shards fail on namespace fixtures (setgroups permission), chattr on unsupported filesystems, process-census trust checks, and recovery and frozen-release expectations. At draft time, main still failed repository-ci (run 47724650087 at 00f829fd, 2026-12-07).

Triage 2026-12-08: still open, but refresh that dated run evidence at the start, because the 2026-12-07 run may no longer describe main. This is distinct from #1594 nightly-timeout-notifier, which covers a timed-out scheduled run staying silent rather than the hosted recovery failures themselves.

# Design

Classify each hosted failure as runner-environment (skip with the environment proof recorded, never silently), product bug (fix), or expectation drift (update with reason). The recovery gate goes green on the hosted runner or the remaining reds are named with owners.

# Acceptance Criteria

- Repository-ci is green on main, or every red is classified with a linked fix or skip proof.
- Environment skips prove the environment property they claim.
- The nightly tracker (GitHub #134) reflects the same state.

# Notes

GitHub #336 (the owner, 2026-11-16). Related: GitHub #134 nightly tracker, GitHub #337 JSON semantics (fixed in 4bf94d0de), and #1594.

[galaxy-preview wrkbox] Two product bugs from hosted run 50735119203 are fixed on
`wrkbox/hosted-compatibility-reds`, and neither was a runner-environment gap. The
Rust 1.85 lane couldn't compile wrkslotsd because its create writer compared the
string git printed with a `PathBuf`, an impl newer than the declared MSRV; it
compares paths now, as the Python edition did. The Python 3.10 wheel lane died
asking local-ci-hub for help in an environment that installed the distribution
alone without dependencies, because the tool imported its declared `tomli` at
module scope. Surveying the rest of that fail-fast check found wrkslots queued
right behind it with the same import and no declaration at all, so both tools now
declare `tomli` on 3.10 and load it only where a TOML file is read, pinned by a
startup test that blocks tomli and reports 3.10. What's left is the rest of this
issue: the 3.10 test shards in that run still timed out with namespace, census
and frozen-checkout failures, and #3243 ci-compatibility-selection owns how much
those lanes run for a given change.
