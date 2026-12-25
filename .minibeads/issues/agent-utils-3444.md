---
title: 'quarantine-expiry-ignored: a dated load_quarantine never lapses in a pytest session that also collects py/tests, and the summary says it ran'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- validation
- quarantine
created_at: 2026-12-25T07:12:00+00:00
updated_at: 2026-12-25T08:31:00+00:00
---

# Description

[sonnet 5.5] A `load_quarantine` case that carries an expiry date is meant to
lapse and run again on that date. In any pytest session that also collects a
file under `py/tests/`, it does not: it stays deselected for good, and the
terminal summary says the opposite.

Two collection hooks both implement the quarantine, and they disagree.

- `py/wrkslots/tests/conftest.py` (#1267 wrkslots-load-robust, extended by
  #2065 hot-host-census-tests) honours
  `load_quarantine(issue=..., expires=YYYY-MM-DD)`. After the date the case is
  kept and listed under "load quarantines past their expiry run again".
- `py/tests/conftest.py` (#1403 restore-drill-load-flake) deselects every item
  that carries the marker, whatever its `expires`, unless
  `AGENTCTL_INCLUDE_QUARANTINED=1` or `-m load_quarantine` is given. It never
  reads `expires`.

Once pytest has loaded a conftest, its hooks apply to the whole session. The
wrkslots component's Python shards pass `tests/test_wrkslots_*.py` (under
`py/tests/`) and `wrkslots/tests/*.py` in one session, so the second hook
removes what the first one kept. Both hooks also store their list in the same
attribute, `config._quarantined_nodeids`, so each summary block prints the
other hook's deselections as its own.

## What was seen

The three #2459 wrkslots-remove-item-wallclock-budget cases in
`py/wrkslots/tests/test_shared_submodules.py` carry `expires="2026-12-12"`:

- `test_remove_accepts_shared_placed_submodule_in_flat_layout`
- `test_remove_never_loses_index_only_blob_of_private_clone`
- `test_remove_keeps_every_linked_worktree_index_of_private_clone`

In a full gate of commit `c936e75b6bf3` on 2026-12-25, all 16
`python.wrkslots.shard-N` logs list the three as expired ("run again") and
again as quarantined. The per-case timing inventory, which is the collection
left after sharding, holds 49 of the 52 test functions in that file and
none of these three. No record anywhere in the run shows them executing, and
nothing else flagged it: all 83 steps passed. Receipts from earlier farm runs
of the same stack record the same absence.

## Reproduction

From `py/`, with `--collect-only -q -c pyproject.toml --rootdir=.`:

- the file alone: 52 collected, the three included;
- the same file plus `tests/test_wrkslots_shadow.py`: 61 of 64 collected,
  3 deselected, the three absent;
- the second command with `AGENTCTL_INCLUDE_QUARANTINED=1`: 64 collected.

Run on their own with both opt-in variables set, the three pass (3 passed in
441 s on a heavily loaded machine), so this is lost coverage, not a known
failure.

## Why it matters

The expiry date is what keeps a quarantine temporary (#2065). Where the
agentctl hook is also loaded it is decorative: an expired case never returns to
the gate that was supposed to bring it back, extending the date changes
nothing, and the "run again" banner is false. A named case that is absent from
the inventory passes the run silently, so the gap is invisible unless someone
reads the inventory against the file.

# Design

- Make the quarantine one implementation that both conftests (or the shared
  plugin the component runner loads) use, reading `expires` the same way, with
  the opt-ins and `-m load_quarantine` behaving as they do now.
- Keep one list per source instead of the shared `_quarantined_nodeids`, so a
  summary block names only what its own hook removed, and print each excluded
  case once.
- Treat an expired case that is collected and then removed as a runner fault
  that the summary names, rather than a quiet deselection.
- Decide #2459's own fate deliberately once expired cases really run: either
  land its fix first, or extend the date, which will then take effect.

# Acceptance Criteria

- A test loads both conftests in one session and checks that a case whose date
  has passed is collected, a case whose date is in the future is deselected,
  and each opt-in still restores its cases.
- A shard that contains an expired case lists it once, and it appears in that
  shard's case-timing inventory.
- The three #2459 cases above run in the gate and pass, or #2459's fix has
  landed, or their date is extended on purpose and that extension takes effect.
- Every claim in the quarantine summary matches what the session ran.

# Notes

Found while judging the gate for #3384 shared-submodule-worktree-pin and
#3386 dead-private-module. That stack's gate was green; the three cases were
run solo once instead. This issue is the coverage gap, not a defect in that
stack. Related: #2459 wrkslots-remove-item-wallclock-budget and
#1403 restore-drill-load-flake.

[galaxy-preview] 2026-12-25: `py/load_quarantine.py` is the one implementation both conftests register with, and it decides once per session. Each tree keeps its own quarantined and expired lists and its own opt-in, `-m load_quarantine` still asks for the marked cases themselves, and the git stand-in cases stay with the wrkslots source. The summary is checked against the collection the session kept, so a shard lists an expired case only when it holds it; pytest's own filtering and the shard partition, which `scripts/run_pytest_shard.py` now records before it deselects, explain an absence, and anything else that removes an expired case is a named runner fault that fails the session. Mixed-session tests cover both directions in both trees, each opt-in alone, the mark expression, a rogue hook in both its polite and silent shapes, and two real shards judged by their timing inventories.

The three #2459 cases come out of quarantine deliberately in the same change rather than by expiry. #2219 wrkslots-cpu-time-budgets already made the item budget CPU-primary with deterministic tests, and the long removal work runs outside the registry lock now, so the Dec 5 note saying the fix hadn't landed was stale. #2459 stays open for its hot-host and Rust-parity criteria, and the gate for this change is the namespaced evidence: if a case of the trio reds there, it gets classified with controls rather than waived, with the runner's 600 s per-test wall timeout sitting below the item's 750 s hang backstop as a named risk.

The cold review then pushed the judgement later, since a hook at collection finish or in the run loop could still delete an expired case under a green banner; the summary now judges `session.items` at session finish and only upgrades a pass or a no-tests result. Session safety wins over expiry and a negated mark expression isn't an opt-in, a typo in the marker refuses by name before any opt-in, foreign-tree ownership has committed tests in both orders, and the trio carries the established `timeout(1800)` backstop, because the runner's 600 s default bounds the whole test while the item's 750 s backstop covers only pre-deletion work.
