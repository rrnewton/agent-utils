---
title: 'validate-plan-honesty: a shared cross input plans its differentials, and hosted validation can pass as checked out'
status: open
priority: 1
issue_type: bug
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] The five cross differentials came back to the main
phase carrying only component labels (#1249 cross-differentials-robust), but
the machinery around them still speaks about the label they dropped. Editing
`cross/differential.py` itself — the runner all five execute through — plans
none of them, and every plan prints "cross differentials disabled by default"
beside steps it's about to run. A contract test even asserts that stale line.

Hosted validation has the same shape of problem, and I observed it rather
than inferring it. No workflow checks out submodules, while hygiene builds
the pinned `mb` from `ext/minibeads` and a hosted runner has no sibling clone
to recover it from. Both issue-parse steps therefore fail on every hosted
run, including a push that changed only issue files (run 50608592607,
2026-12-20: 27 passed, 2 failed, and the two were exactly those steps). The
same runs install a floating mypy, which took 2.5.0 and reported errors in
untouched files where 1.18.2 is clean, so a hosted pass and a local pass
aren't the same check. Farmd's Windows and musl lanes also trigger on push
only, so a pull request doesn't test its own commits on those targets.

This is one change because the planner fix already owes the full contract —
`scripts/validate.py`, the Makefile, the cross fragment and the two
validation workflows each select everything — so the rest rides at close to
zero marginal local cost. The hosted half isn't exercised by that gate,
though, since the contract tests only parse YAML, so a hosted run has to be
named before this lands.

# Design

- A shared cross trigger plans the whole cross fragment through
  `explicit_group_steps`, the way an explicit cross group already does,
  instead of forcing in steps carrying `gate-exclusive`. The addition
  happens before the disabled drop, so it can't resurrect a step that's off
  until it's robust. One tool's own cross files still buy only that tool's
  component steps, and `--cross-all` / `--cross-differentials` become real
  ways to force the fragment into a selected plan.
- The plan, the help, the module docstring, the Makefile and the cross
  fragment's comment say what's true now. The disabled note prints only
  when a labelled step really was dropped.
- The hosted validate job and the nightly check out `submodules: true`, and
  both pin `mypy==1.18.2` in the install line they deliberately keep
  identical. The issue-parse remedy names plain git first, since a public
  runner shouldn't be told to use this repository's network wrapper.
- Both farmd target lanes take `pull_request` on the same paths as `push`.
- `_parse_lock` is memoised on its text. The self-test inventory asks about
  every repository path and each of the roughly 1,200 crate paths expands
  over the same lock, which took the self-test from 9.9s to 1.5s when I measured both trees, CPU spent in a hygiene step
  that runs on every change.

# Acceptance Criteria

- `cross/differential.py` and `rs/Cargo.toml` each plan all five
  differentials, pinned by a contract test that also shows one tool's cross
  file doesn't buy another tool's. That test and the workflow tests were red
  before the change.
- No plan calls the differentials disabled while running them.
- A contract test pins the submodule checkout, the mypy pin, and farmd's
  pull-request paths matching its push paths.
- The change gates as the full contract on a gate host. Nothing here lands
  on focused evidence alone, because the planner is what decides whether
  everything else runs.

# Notes

[galaxy-preview mu-debloat] What this doesn't do is make the nightly green.
Its latest scheduled run failed seven of eight shards for reasons that are
mostly real hosted-environment gaps — namespace, census and sudo-guard cases
above all — beside the two defects fixed here. #3244 nightly-super-run owns
that design, and #1594 nightly-timeout-notifier still owns the red series.
