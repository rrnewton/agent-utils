---
title: 'agentctl-trylock-fork-window-audit: every lock taken without waiting, and every lock a no-wait taker contends for, released by close alone can look busy while a child forked by another thread has not exec''d'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T22:30:00-05:00
updated_at: 2026-11-30T22:30:00-05:00
---

# Description

A flock belongs to the open file description. A child that any thread of the process forks keeps a copy of every open description until it execs, so a lock released by close alone stays held through that window. A taker that never waits, or retries only briefly, can then see a free lock as busy, and skip a pass, refuse, or report a live holder. On a hot host the window is long enough to matter. This class produced #2604/#2487 (fixed in 5de62fd94 with `agent_queue::fsio::HeldLock::unregistered`) and #2594 (the tab-hygiene lock, c76b3c16e). `HeldLock::new` and `HeldLock::unregistered` unlock explicitly on drop, so a lock held through them is not affected. Only a plain `File` released by drop is.

The non-test try-lock sites on main (c76b3c16e), with what was seen while gathering them. The release side and the takers of each are the audit's job:

| Site | Take | Retry | Release seen |
|---|---|---|---|
| rs/agentctl/src/restore.rs:5991 (tab hygiene) | exclusive | none, skips the pass | explicit (#2594) |
| rs/agentctl/src/headless/wrapper.rs:2881 (headless.lock) | exclusive | none, exit 75 | HeldLock::new |
| rs/agentctl/src/agent_watch.rs:6273 | exclusive | none, refuses | HeldLock::new |
| rs/agentctl/src/team_driver.rs:1009 (one-driver lock) | exclusive | none, None | HeldLock::new |
| rs/agentctl/src/services.rs:360 (refresh lock) | exclusive | none, refuses | HeldLock::new |
| rs/agentctl/src/chat_service/channel_lock.rs:114 | exclusive | none, refuses | HeldLock::new |
| rs/agentctl/src/subagents/session_follow.rs:136, :153, :171 (record locks) | exclusive | none | to check (HeldLocks) |
| rs/agentctl/src/chat_runtime.rs:7814, :8228 (runner lock as a stopped-runner check) | exclusive | none, refuses | to check: how the runner's lease releases (:8492) |
| rs/agentctl/src/chat_runtime.rs:8492 (runner lease) | exclusive | loop with RUNNER_LEASE_RETRY_DELAY | to check |
| rs/agentctl/src/chat_runtime/observe.rs:378 (runner_lease_held probe) | shared | none, reports held | probe; a stale copy reads as a live runner |
| rs/agentctl/src/inbox.rs:571 (`.deliver.lock`, wait false) | exclusive | none in builds (TEST_LOCK_RETRY is zero), 500 ms of 10 ms naps under test | plain File, close alone |
| rs/agentctl/src/lineage.rs:548 | exclusive | 50 ms naps to LOCK_WAIT | to check |
| rs/agentctl/src/pane_admission.rs:135 | exclusive | 50 ms naps to a deadline | to check |
| rs/agentctl/src/agent.rs:5166 (lock_target_with) | exclusive | 50 ms naps | to check |
| rs/agentctl/src/agent.rs:9250 (acquire_queue_lock) | exclusive | 1 ms naps | HeldLock::new |
| rs/agentctl/src/subagents/turn_runner.rs:700 | shared | 10 ms naps | to check |
| rs/agent-queue/src/queue.rs:359, :373 (claim lock, claim_owner_alive probe) | exclusive | none | HeldLock::new; the probe reads a stale copy as a live drain |
| rs/agent-queue/src/fsio.rs:297, :366, :369, :382 (lock helpers) | both | per helper | to check |

The registry layout migration's no-wait takes are #2636. The Python edition (`fcntl.flock(..., LOCK_NB)` in py/agentctl) is not listed here and needs the same pass.

# Design

- For each site: find who releases the lock (explicit unlock, or close alone) and every taker that contends for it without waiting or with a short bound. A close-alone release matters only where such a taker exists.
- Where it matters, hold the lock in `HeldLock::unregistered` (or `HeldLock::new` where the per-thread registry applies), as in 5de62fd94 and c76b3c16e. Add the deterministic test pattern from c76b3c16e: a child parked in `pre_exec` on a pipe while the lock is held, the guard dropped, and the next no-wait take must succeed while the child is still parked.
- Probes that read "held" as "a live holder" (observe.rs:378, queue.rs:373) cannot tell a stale copy from a holder. Note what a false "held" costs at each one: a skipped recovery pass is harmless, a refusal shown to a person is not.
- Do the same pass over the Python try-locks.

# Acceptance Criteria

- Every site above, and every Python `LOCK_NB` site, is classified in Notes: release (explicit or close alone), its no-wait or short-bound takers, and the decision.
- Each close-alone lock that has such a taker unlocks explicitly, with a parked-child test that fails on the close-alone release.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. The sites were gathered with `grep -rn 'try_lock_exclusive\|try_lock_shared' rs/agentctl/src rs/agent-queue/src` on c76b3c16e, test modules excluded. Related: #2604, #2487, #2594, #2636, owner rule 346.
