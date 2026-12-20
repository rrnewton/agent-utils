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
- `rs/Cargo.lock` is judged on its diff, and both cases close over both
  locks' dependency graphs. A version line can't trust the manifest's
  reverse dependencies instead, because the source change that earned the
  bump travels with it and the manifest already forgets a real user: wrkviz
  depends on agent-harness, while `rs/agent-harness/` resolves to agentctl
  and agent-teams only. The text also has to stand in Cargo's generated
  shape, since the package checker reads it as text and its nodes aren't in
  the RUST group, and only identical texts select nothing. RUST stays either
  way, though it proves less than it first seemed: workspace clippy isn't
  `--locked`, and the launcher builds that are exclude farmd.
- `validation/components.json` is judged on its entries. Changed entries and
  their dependents run, closing through both sides so a removed dependent
  isn't forgotten. Schema and inventory are already hygiene's, but
  repository-infrastructure stays on any edit that changed an entry, because
  the graph contract that judges manifests is that component's.
- A crate's own paths close over the current lock's dependents too. The
  lock diff alone couldn't cover the realistic library change, because
  `agent-harness` has sat at 0.1.0 since it was created and its behaviour
  changes move agentctl's line instead (`a96fac3ef6`), while a source-only
  change was exposed even before this fix. `selection_for` takes the
  current lock text — main passes the working tree, a lock diff's after
  side stands in without one — and a missing, unreadable or unprovable
  lock, a directory under `rs/` that isn't a workspace crate, and a
  dependent nobody owns all run everything, the same way an unclassified
  path does. The broad lock groups wouldn't do there, since they carry no
  Python component tests. Adding wrkviz to agentctl's manifest dependents
  wasn't the fix either: it would tax every agentctl lane for a harness
  gap.
- Anything unproved keeps the old rule whole. That covers a caller with no
  diffs for the diff-routed files, an added or deleted file, a parse
  failure, a workspace member arriving or leaving, a package no crate
  reaches, a crate nobody owns, a structural manifest change, and any move
  in `separate_test_files`. Crate source is the deliberate exception to
  "no diffs means the old answer", and it only ever widens.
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
- Every unproved case in the tests keeps the broad rule or runs everything,
  and a caller that passes no diffs gets the old answer for the diff-routed
  files. Every workspace crate's source selection covers the owners of the
  crates the lock says use it, pinned by a contract test that reads the
  members, the lock and the manifest itself.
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

[galaxy mu-condor] A cold review then found three holes, and each one now has
a test that was red against `6f96617729` before the fix. The version-only
case closes over the lock graph, so a real agent-harness version line brings
wrkviz and its Python shards. A proved manifest diff keeps
repository-infrastructure, so rerouting `py/tick_hub/` to farmd keeps the
graph-contract node in the plan. The lock parser renders its records back
the way Cargo writes them and refuses anything that doesn't round-trip, and
packages that didn't move while the text did keep the broad rule. I
remeasured all five ranges with the shared-cross trigger included this time,
and nothing moved: 78, 53, 71, 103 and 52 steps, with exactly the same step
sets as `6f96617729`. The contract suite passed 85 tests, the self-test
passed, and strict mypy stayed clean.

[galaxy mu-condor] The delta review found hole 1's realistic shape still open:
harness source beside an agentctl bump skipped wrkviz, because the harness
never moves its own line. Crate paths now close over the current lock graph,
so that range and a source-only change both bring wrkviz, while an ordinary
agentctl lane doesn't. I remeasured all five ranges against the current lock
and graph, with the shared-cross trigger included, and none of them moved at
all: 78, 53, 71, 103 and 52 steps in detector, Windows, catalog, Eden and
installer order, with exactly the same step sets as `4a54bddb64`. The
realistic harness range is the one that changed. In miniature it's 70 steps
against 58 without wrkviz, and the actual `a96fac3ef6` change selects 90
against 78; the twelve extra steps are wrkviz's Rust test, Python shards,
package and browser checks, which is the coverage that was missing rather
than a saving given back. `agent-harness` is the only one of 27 crates whose
answer changes today. The `--all` cross filter also has its missing test now,
with diffs passed in, and it keeps everything whenever selection itself came
back running everything — otherwise a crate whose dependents couldn't be
proved would still filter on the manifest's components.
