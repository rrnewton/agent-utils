---
title: 'agentctl-layout-migration-held-check-fails-open: the layout migration decides a wrapper-held agent is free when its lock line is missing from a /proc/locks read, and moves it'
status: closed
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- safety
created_at: 2026-11-30T21:57:00-05:00
updated_at: 2026-11-30T23:55:00-05:00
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

## Resolution

Fixed in 883563d99 and aca4cc49f (2026-11-30, cl-flaketriage). They landed as 011a1d3be and 08a4aaf9c, replayed onto main; every changed file is identical to the gated one (blob check on all six files).

- Cause: the migration decided "in use" from `/proc/locks` alone, and a read of `/proc/locks` can miss a held lock's line under lock churn (3 of 2000 reads in a probe), so the check failed open and could move a wrapper-held agent.
- Fix, both editions:
  - the migration takes each lock file in the agent directory itself (LOCK_EX without waiting, no O_CREAT on the take) and holds them through the rename and fsyncs; on WouldBlock it refuses, naming the holder when `/proc/locks` shows it;
  - candidates are every `*.lock` at the top level and one level down plus `queue/inflight/*.claim` (the Python pane drain holds only an item's claim while it types);
  - a move first creates the starters' lock files (`headless.lock`, and the queue's when `queue/` is a real directory) inside the directory being moved, so a wrapper starting mid-move opens the held lock and exits 75; a dry run creates nothing; the directory is listed again until a listing finds nothing new;
  - any error listing the directory, a subdirectory or `queue/inflight` refuses the agent ("cannot list its lock files"), so a failed listing never reads as nothing held (cold-review fix, aca4cc49f);
  - every lock, lifecycle and identity included, is unlocked explicitly before close.
- The headless wrapper (Rust only; Python has no wrapper path) checks after its lock that `headless.lock` still names the held inode, and refuses a directory that moved between its open and its lock.
- Lock order: the migration waits (bounded) only for the lifecycle and identity locks, before it holds any inside lock; every inside take is non-blocking, and no drain waits on lifecycle or identity while holding `.delivery.lock`, so there is no cycle. A flock follows the inode across the rename.
- Tests, both editions unless marked:
  - hidden holder (`/proc/locks` hidden): a held `headless.lock`, delivery lock or claim keeps the agent, in the dry run and the apply; the dry run creates no file;
  - held across the move: in a hook just before the rename, a starting wrapper (Rust: the real `wrapper::try_lock`, which gets None) and fresh takes of the queue locks and a claim are refused; a child forked there must not keep any lock after the move;
  - re-listing: a lock that appears after the first listing keeps the agent;
  - a listing error for the agent directory, `queue/` or `queue/inflight/`, each while a lock in it is held, keeps the agent;
  - Rust wrapper: a directory moved between open and lock is refused and the lock given back.
  Red first on the old code in Python (the listing-error cases on 883563d99); negatives, each red at its own assertion: 6 in Python, 11 in Rust.
- The original test passed 30/30 twice under the flock churn that reproduced it (load1 255 and 217; main was 29/30).
- Gate pass on aca4cc49f: 66 steps, full selection, none failed, incomplete or known-red. A cold review of 883563d99 found the listing-error path (fixed in aca4cc49f); the cold check of aca4cc49f was READY.

Follow-up notes from that check (not blocking):
- The guide and docstrings say a symlinked `queue/` is not descended, but the lstat of `queue/inflight` follows a `queue` symlink, so claims behind one are listed and taken (the safe side); the wording should say so.
- A `queue` that is a regular file now gives ENOTDIR at `queue/inflight`, so that agent is refused on every run; the reason could say "queue is not a directory".
- The older working-directory check (`working_inside`) still swallows `/proc` read errors; it is secondary to the lock take, and belongs with the #2635 audit.
