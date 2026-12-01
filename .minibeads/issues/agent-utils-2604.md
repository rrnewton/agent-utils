---
title: 'agentctl-cancel-readiness-wait-delivery-lock-flake: cancel_during_a_readiness_wait_stays_cancelled_and_is_not_written_back gets Pending when its re-lock of the queue delivery lock meets WouldBlock after the runtime is cancelled'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T13:26:00-05:00
updated_at: 2026-11-30T21:13:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `agent::tests::cancel_during_a_readiness_wait_stays_cancelled_and_is_not_written_back` (#1775 (c)) failed in 2 of 24 full parallel library runs on 2026-11-30, both on the `#2575` change, at the `.expect("the drain completes")`:

    the drain completes: Pending(UndeliveredMessage { message: "cancelled while waiting for a lock of queue; nothing was typed .../herdr-agent-rust-cancel-during-readiness-...: cancelled while waiting to lock queue delivery: .../.delivery.lock", ... })

The test's fake cancels the prompt on its second pane check (`agent::cancel`, which takes and drops the queue's delivery lock) and sets the caller's runtime to cancelled at the same moment. The drain then takes the delivery lock again. `agent_queue::fsio::lock_exclusive` returns `Cancelled` only when `try_lock_exclusive` meets `WouldBlock` and the waiter is already cancelled. So the red needs someone to hold this test's own per-test `.delivery.lock` at that moment, and with the runtime cancelled the drain gives up on the first `WouldBlock`.

Likely holder (not yet shown in the failing runs): a child process forked by another test thread. `agent_queue::queue::lock_delivery` returns a plain `File` and the lock is "held until the returned file is dropped"; it is released by `close`, not by an explicit unlock. A `flock` belongs to the open file description, so a child forked while `cancel` held the lock keeps it held until the child execs or exits, even though the parent has closed its descriptor. The full library run forks many children (wrapper harnesses, fake agents), at 316 test threads.

The mechanism, shown in isolation (`ofd-fork-demo.py`, event-driven, no sleeps): take the flock through an `O_CLOEXEC` descriptor, fork a child that waits on a pipe before exec, close the parent's descriptor, then try the lock through a new descriptor:

    close-only: re-lock while child pre-exec -> WouldBlock; after child exec+exit -> acquired
    unlock-then-close: re-lock while child pre-exec -> acquired; after child exec+exit -> acquired

It predates `#2575`. Because `#2575` touches `agent.rs`, coordb asked for a baseline. It ran on the base fc5e3f13b, in a separate worktree with its own target directory, in the configuration of both reds: full library runs, default 316 threads, no CPU quota, `nice -n 10`. The test failed 2 times in 13 runs (runs 5 and 13; the run stopped at the second red), with the same message at that tree's `agent.rs:8962`. load1 per run (start to end): 182.8-174.2, 174.2-203.7, 203.7-194.3, 194.3-182.5, 180.7-183.3 (red), 183.3-173.7, 173.7-172.2, 172.2-175.3, 175.3-186.4, 186.4-231.3, 231.3-311.9, 311.9-232.9, 232.9-199.1 (red).

# Design

- Show the holder first: in the test, hold a child between fork and exec (a `pre_exec` that waits on a pipe) across the fake's `cancel`, and show the drain's re-lock then meets `WouldBlock` and returns `Pending`. That is a deterministic repro of the red, with no clock.
- Product fix, if the repro holds: release the delivery lock explicitly (`LOCK_UN`) before the descriptor closes, as `fsio::HeldLock` already does for locks it registers, so a child that has not yet exec'd cannot keep it. The same applies to the drain's own queue lock and any other lock taken through a plain `File`.
- Separately decide what a drain should do when its runtime is cancelled while the lock is briefly held by someone else: today one `WouldBlock` ends it as `Pending`. The test's contract is that a cancelled readiness wait still completes and leaves the prompt cancelled.
- If neither lands promptly, disable only this test with `#[ignore]`, naming this issue, and keep the issue open for its return.

# Acceptance Criteria

- A deterministic test shows the fork-inheritance case: a child held between fork and exec does not keep the queue delivery lock after its holder releases it.
- `cancel_during_a_readiness_wait_stays_cancelled_and_is_not_written_back` passes repeatedly in full parallel library runs at the default thread count: 25x unloaded, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- No verdict depends on a wall-clock window; the repro waits on a pipe, not a sleep.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, found during the `#2575 agentctl-lib-tests-parallel-flake` acceptance; the number is from coordb. The two reds: `acc-full-4` on 34adbc63e and `acc2-full-4` on f065eba48, both full library runs at the default 316 threads with no CPU quota. In the 20 retained gate logs of `rust.agentctl.test` (4 test threads) it ran 11 times and passed every time. Related: `#2575`, `#1775`, `#2022`, `#1723` (a thread's own lock never contends), `#2487` (whose "tombstoned" red may share this holder; not yet shown), owner rule 346. In base run 5, `agent::tests::a_typed_prompt_whose_commit_lock_failed_is_quarantined_by_the_next_drain_without_retyping` also failed ("submission never reached its first input"); whether it shares this holder is not yet shown. cl-flaketriage keeps the run logs and the probe.

## Resolution

Fixed in 5de62fd94 (2026-11-30, cl-flaketriage), with #2487. It landed as 470dd703d replayed onto main; the change's two files are identical to the gated ones:

    $ git rev-parse 470dd703d:rs/agent-queue/src/fsio.rs 5de62fd94:rs/agent-queue/src/fsio.rs
    4a80f289d5b7d87dba9b3104b84435b6f6a1ad4e
    4a80f289d5b7d87dba9b3104b84435b6f6a1ad4e
    $ git rev-parse 470dd703d:rs/agent-queue/src/queue.rs 5de62fd94:rs/agent-queue/src/queue.rs
    66ad8d9a9188b693204131d17fb92b36829d19bb
    66ad8d9a9188b693204131d17fb92b36829d19bb

- Cause: `queue::lock_delivery` returned a plain `File`, released by close alone. A flock belongs to the open file description, and a child forked by another thread shares it until its exec. So a released delivery lock stayed held for that window, and the drain's re-take after the fake's cancel met `WouldBlock` with its runtime cancelled and gave `Pending`. 2f5627ffe had added `fsio::HeldLock` for exactly this, but `lock_delivery` was missed.
- Fix: `fsio::HeldLock::unregistered` unlocks explicitly on drop (LOCK_UN before the file closes), without entering the per-thread registry, so same-thread contention is unchanged. `lock_delivery` returns it. All 12 callers only hold and drop the guard.
- A deterministic test: a child parks in `pre_exec` on a pipe while the lock is held, the guard is dropped, and a new description's NoWait lock must succeed. Red first on main: it fails, "the released delivery lock stayed held by a child between fork and exec". Negative: the guard with its explicit unlock removed fails the same way.
- Gate pass on 470dd703d: 54 path-selected steps, none failed, incomplete or known-red; the #2604 test and `rust.agent-queue.test` ok. Cold review: READY, nothing at MUST or SHOULD.
- Evidence: agent-queue 40/40; the #2604 test alone 20/20; `queue_retire::` 20/20; `agent::tests::` 5/5; `headless::wrapper::` 3/3; full 316-thread library runs 5/5. Main also passed those slower full runs; the deterministic test carries the cause.
- Review nits, for a follow-up commit: the new test can hang if the fork itself fails (close ready_write on the spawn error so the read sees EOF), the pipe fds leak on a panic, and agentctl's test lock holders could use the new guard.
- Follow-up landed as b8ba96ffb (gated as d77cd6284, test file identical): the fork-window test closes the child's pipe ends when the spawn returns, so a failed fork gives end-of-file instead of a hang (negative: the old version hung until a 60 s timeout), and every pipe end is owned and closed on every path. The review's optional nit 3 (agentctl's test lock holders) was not taken.
