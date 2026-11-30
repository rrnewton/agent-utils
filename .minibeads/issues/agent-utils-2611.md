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
updated_at: 2026-11-30T15:29:00-05:00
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

2026-11-30, cl-flaketriage: hardened in 784e9da56 (gated as cdd7ee303: pass, 75 steps, no failed, incomplete or known-red step; replayed onto main, test file blob identical). The cause of the one sighting is still not shown, and this issue stays open for it.

- What is shown:
  - In the failing run the interpreter was the gate's direct-python symlink to the plain host Python, which puts `PYTHONPATH` second (after the script directory) and has no site or user customize hooks. So the pinned tree's package cannot have been importable when the probe ran.
  - `tar` extracts a stream cut at a member boundary and exits 0 with only the leading members (a cut mid-member exits 2). The old fixture's checks (`git archive` exit 0, `tar` exit 0) therefore could not rule out a partial old tree.
  - Red first on main: a `git archive` stream cut just before `py/` (exit 0) reproduces the gate's exact assertion, `.../site-packages/wrkslots/cli.py`.
- The change, test-side only:
  - the fixture requires tar's end-of-archive marker and the files the old party needs, and fails, never skips;
  - the old party and its probe start with `-s`;
  - a failed probe reports the interpreter, `PYTHONPATH`, what the pinned tree lacks, and its output.
  - Three deterministic tests and three negatives (each removed check fails its test).
- Repro attempts, both negative: the test alone 30/30 in the shard's user and PID namespace (load1 193 to 211); `git archive 096a8d74` 150/150 byte-identical through the host git launcher in a PID namespace (load1 209 to 237).
- Acceptance: 10/10 under CPUQuota=800% and 10/10 in the namespace (load1 148 to 192), and the whole file 2x. No run was at load1 >= 237, so no hot-host claim.
- If it recurs, the red now names the cause: a short archive, a missing file, or the probe's `sys.path`.
