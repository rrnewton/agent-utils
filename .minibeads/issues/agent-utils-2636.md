---
title: 'agentctl-layout-migration-held-check-fails-open: the layout migration decides a wrapper-held agent is free when its lock line is missing from a /proc/locks read, and moves it'
status: open
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- safety
created_at: 2026-11-30T21:57:00-05:00
updated_at: 2026-11-30T21:57:00-05:00
---

# Description

SAFETY. The registry layout migration must leave an agent whose wrapper holds its lock: wrong registry moves have bricked lanes before. On the nightly main-tip gate on b852e8566 (2026-11-30, 9:00-9:44 PM ET, beside two other full gates), `python.agentctl.shard-1` failed `tests/test_agentctl_lifecycle.py::test_layout_migration_leaves_a_wrapper_held_agent_and_moves_an_identity_agent` (:3465). The test holds `served/headless.lock` with `flock(LOCK_EX)` and calls `registry_layout.migrate(registry, apply=True, wait=0)`, and the migration moved the held agent anyway:

    assert report["moved"] == ["identity"]
    AssertionError: assert ['identity', 'served'] == ['identity']

How the held check works today. In the Python edition, `_unmovable` asks `_held_lock_inside`, which asks `_flock_holder` for each `*.lock` in the agent directory and one level down (py/agentctl/registry_layout.py, about lines 369-418). `_flock_holder` NEVER probes the lock. It reads `/proc/locks` and looks for a FLOCK line naming the file's inode. No line means "not held", and the directory is moved. The Rust edition does the same through `lock_wait::holder_of` (rs/agentctl/src/registry_layout.rs, `held_lock_inside`). So the check fails OPEN whenever a read of `/proc/locks` misses a held lock's line.

Shown on 2026-11-30, on this host, where `/proc/locks` held about 10,600 lines:
- A probe holding one flock and reading `/proc/locks` the way `_flock_holder` does (`Path.read_text`, 2000 reads): 0 misses quiet; 3 misses in 2000 with four processes cycling flocks on 300 files. A read can miss a lock that is held throughout. `/proc/locks` is a seq_file read in chunks, and the lock list changes between chunks.
- The test alone on main: 30/30 quiet. With the same flock churn: 29/30, with ONE failure in exactly the nightly form (`['identity', 'served'] == ['identity']`).

So this is a real product race in the safety check, not a test artifact. A busy host (many flocks churning, as during gates) makes it likelier.

# Design

- Decide "held" by the lock itself, not by `/proc/locks`. For each candidate lock file, TAKE the lock without waiting (`flock(LOCK_EX|LOCK_NB)`) from a fresh description. If it is WouldBlock, the agent is held: refuse, and name the holder from `/proc/locks` when a line is found (otherwise "held by another process").
- HOLD the taken locks across the directory move, and release them only after it, with the explicit-unlock guard (`HeldLock::unregistered` in Rust; `LOCK_UN` before close in Python), so nothing can take the lock mid-move.
- Check, before landing:
  - lock ordering: can taking a wrapper's `headless.lock` (and a drain's `queue/.delivery.lock`) deadlock against a wrapper starting up, or against any other lock the migration holds at that point;
  - whether a directory whose lock file this process holds can be renamed safely on the filesystems in use (the lock follows the inode).
- Both editions.

# Acceptance Criteria

- A deterministic test, in each edition: a lock held by another description whose `/proc/locks` line is hidden (for example a fake holder lookup that returns none) still makes the migration refuse that agent.
- A test that the locks are held across the move: a second taker during the move fails.
- `test_layout_migration_leaves_a_wrapper_held_agent_and_moves_an_identity_agent` passes under the flock churn that reproduced it (record runs and load1).
- The lock-ordering and rename questions are answered in the change, with a test where one can be written.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Raised by the liaison as a safety question (1382). Evidence: the nightly gate's step log, and cl-flaketriage's probe and churn experiment. Related: #2604 and #2594 (other flock races on a busy host), #2635 (try-lock audit).
