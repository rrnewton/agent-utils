---
title: 'wrkslots-heartbeat-race-test-imports-user-site: test_old_and_new_heartbeats_racing_one_registry_both_complete loaded wrkslots from the user site-packages instead of the pinned old tree'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-11-30T13:49:00-05:00
updated_at: 2026-11-30T13:49:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The wrkslots test `test_lock_order.py::test_old_and_new_heartbeats_racing_one_registry_both_complete` failed once, in `python.wrkslots.shard-14` on 227ae4a93 (2026-11-30 7:05 AM ET). That change did not touch `py/wrkslots`.

It failed in `_spawn`'s own isolation check, before the race itself ran. `_spawn` starts the "old" party with `PYTHONPATH=<old tree>/py`, where `<old tree>` is the pinned revision `PINNED_OLD` extracted with `git archive`. It then proves that `python -c "import wrkslots.cli; print(wrkslots.cli.__file__)"` resolves inside the old tree. That run printed the copy in the host user's own site-packages (`.../site-packages/wrkslots/cli.py`), so `assert Path(...).is_relative_to(old_tree)` failed.

So the old party's interpreter could load `wrkslots` from the user site-packages. Nothing stops that: the probe and the spawned party run with the full user site enabled.

Why it happens only sometimes is not yet shown. The pinned tree has `py/wrkslots/__init__.py`, and the site copy has not changed since 2026-11-21, so a namespace-package mix-up and a moving install are both ruled out. Two candidates are open: what the interpreter (`sys.executable`) does with the user site and `PYTHONPATH` in the gate's environment, and whether the extracted tree was complete when the probe ran.

# Design

- Make the old party unable to see any other wrkslots: start the probe and the party with the user site disabled (`-s` or `PYTHONNOUSERSITE=1`) and an explicit path, so only the old tree can supply `wrkslots`. The probe stays as the proof.
- Negative: with the user site enabled and the old tree's package hidden, the probe must fail (it must not pass by finding another copy).
- Log the probe's `sys.path` and `sys.executable` in the assertion message, so a recurrence shows the cause.

# Acceptance Criteria

- The old party and its probe cannot import `wrkslots` from the user site-packages or the current tree; the negative shows the probe catches it.
- The test passes 25x in its shard, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- It still shows that an old and a new heartbeat racing on one registry both complete.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the robust-tests triage (item 14); the number is from coordb. Evidence: the gate evidence log of that run's `python.wrkslots.shard-14` step. Related: `#2000` (the old-party probe), owner rule 346.
