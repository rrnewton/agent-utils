---
title: 'ci-compatibility-selection: a pull request tests what it changed on the old toolchains too'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] The pull-request base is right — the workflow
passes the real base SHA with full history, so a pull request is judged on
its own net change. The scope isn't. Compatibility jobs are decided by
grepping the printed plan for `RUN +(rust|workspace)` and
`RUN +(python|workspace)`, and groups aren't the question. Component labels
select steps without selecting their language group, so a documentation
change under a tool plans that tool's Rust tests, Python shards and
differentials while reporting `rust=false` and `python=false`. In the other
direction, one crate's file earns a whole-workspace MSRV test run, and the
Python 3.10 lane runs the entire collection across six shards.

# Design

Decide from steps, not groups, and from JSON once #3242 validate-commit-cli
provides it; the browser and contract outputs already ask about steps and
don't have this problem. MSRV keeps a workspace `cargo check`, which is cheap
beside testing and catches cross-crate breakage, then tests the crates the
plan names. Python 3.10 keeps compileall and the startup contract whole and
runs the named components. An unproved or global selection keeps the full
lanes, the same way the selector fails closed, and dispatch and the nightly
keep a full mode because a toolchain floor is exactly what a periodic full
run should prove.

Cache reuse belongs in the same conversation, carefully. No hosted job
restores a cache today, so a pull request's price is dominated by cold
builds that selection can't reduce, while the MSRV and validate jobs compile
the workspace independently. Any cache needs a key that can't serve a stale
artifact, and it must never reach the nightly, whose coldness is the point.

# Acceptance Criteria

- A one-crate pull request tests that crate on the MSRV, and a change whose
  component steps include Rust can't skip the Rust lane.
- A global or unproved selection still runs the full lanes, pinned by a test.
- No workflow greps group names out of the human plan.
