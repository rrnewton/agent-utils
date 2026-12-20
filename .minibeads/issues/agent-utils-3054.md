---
title: 'validate-selection-precision: a version line, a registered test file, and a Windows lane should not buy the whole contract'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- gate
created_at: 2026-12-20T13:24:00+00:00
updated_at: 2026-12-20T13:24:00+00:00
---

# Description

[galaxy mu-condor] Selection routes by path, and three paths move on the most
ordinary changes in the repository. `rs/Cargo.lock` moves on every crate's
version bump. `validation/components.json` moves whenever a lane registers a
test file. A new `.github/workflows/` file arrives whenever a tool gains a
lane. Each one was buying checks that can't observe the edit, and the owner
asked why gates kept coming back at 409 steps.

I reproduced all five ranges with the selector itself on the current graph
(418 steps, 409 after the disabled steps drop), taking each range's real
changed paths and real file contents. No gate and no cargo ran.

| Range | Before | After | The leak |
|---|---|---|---|
| detector `320728de..7b7021057` | 409 | 78 | one test file registered in `components.json` hit `validation/` |
| Windows `320728de..43af512ab` | 409 | 53 | `farmd-windows.yml` hit `.github/` |
| catalog `2da67a52..021700ab` | 409 | 71 | tick-hub's entry in `components.json`, same rule |
| Eden `fcf21e33..ba511c0c` | 131 | 103 | wrkslotsd's version line bought every Rust test |
| installer `2b782c76..2ac22df1` | 91 | 52 | farmd's version line, same rule |

All five lock diffs are exactly one line. The ablation is the cleanest
evidence that nothing else hid behind them: after the fix each range selects
exactly what it selects with the lock and manifest paths removed altogether,
while Windows costs one extra step because its workflow now selects the
infrastructure tests on purpose.

# Design

- Workflows are routed by what they run. The farmd lanes take RUST and farmd,
  the vibe-talk lane takes vibe-talk, and name-drift joins pages in hygiene.
  The authoritative gate and the nightly stay global, since the first
  consumes this selector's plan outputs to decide its own compatibility
  jobs. An unrouted workflow still selects everything.
- `rs/Cargo.lock` is judged on its diff. When only workspace versions moved,
  the graph didn't move, so those crates' components and dependents run. A
  dependency change closes over both locks' dependency graphs and keeps the
  workspace crates it reaches. RUST stays either way, because workspace
  clippy over every target is what proves the lock still compiles.
- `validation/components.json` is judged on its entries. Changed entries and
  their dependents run, closing through both sides so a removed dependent
  isn't forgotten. Schema and inventory are already hygiene's.
- Anything unproved keeps the old rule whole. That covers a caller with no
  diffs, an added or deleted file, a parse failure, a workspace member
  arriving or leaving, a package no crate reaches, a crate nobody owns, a
  structural manifest change, and any move in `separate_test_files`.
- Toolchains and the contract itself don't narrow. `rs/Cargo.toml`,
  `py/pyproject.toml`, `rustfmt.toml`, the Makefile, `setup`, the graph
  fragments, `common/bin/`, the shared Cargo launcher and `scripts/validate.py`
  all keep what they had, and a `rust-toolchain.toml` nobody routed is still
  unclassified.

One result runs the other way and it's worth naming. A real serde bump selects
140 steps now, against 86 for the broad lock rule, because component labels
bring the Python tests that drive those Rust binaries. The old rule wasn't
conservative there; it was broad in the wrong direction.

## What remains broad

This was a bounded fix, so the audit's other leaks stand. `validation/`'s
fragments and registries are still one global rule, `common/bin/` makes a
one-tool launcher link global, and `scripts/check_no_any.py` buys 301 steps
because every mode that invokes it runs. A file under `cross/` still takes
the whole cross group, which is why the detector keeps dagrun's
differentials. RUST still means workspace clippy and PYTHON still means
repository-wide mypy, so step counts understate what a narrow plan costs.
None of those wants a guess; each wants its own evidence.

# Acceptance Criteria

- The five ranges above select the new counts, with no step added to any of
  them and every owning rust, cross and package step still standing.
- Every unproved case in the tests keeps the broad rule, and a caller that
  passes no diffs gets the old answer for every path.
- `validate.py --list` judges the diffs the change actually holds, pinned by
  a test rather than assumed from the library.
- No broad validation in this lane, so the change doesn't land on this
  evidence alone. Editing the planner selects the whole contract anyway, so
  its own gate is 409 steps on purpose.

# Notes

[galaxy mu-condor] Built on `mu-condor/selection-331` over `7b7021057d`, with
no gate and no cargo run locally. The contract suite passed 81 tests and the
new `--list` wiring test passed after them, `validate.py --self-test` passed with
every workflow pinned, and strict mypy is clean on both touched files. The
range counts come from `selection_for` plus the real graph, the disabled-step
drop and the gate-exclusive partition, which is the same arithmetic `--list`
prints; the Windows tree isn't in this base, so its paths and contents came
from `43af512ab` by `git show` rather than a checkout.
