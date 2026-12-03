---
title: 'proccpu-malformed-stat-skip: an unparsable stat for an unrelated task must not fail the whole CPU scan'
status: closed
priority: 2
issue_type: bug
external_ref: gh-230
created_at: 2026-11-15T17:47:04.000000000+00:00
updated_at: 2026-12-03T06:00:00-05:00
closed_at: 2026-12-03T06:00:00-05:00
---

# Description

ProcessGroupCpu measurement scans procfs for group members. A stat read that succeeds but does not parse (for example an empty or truncated read of a task exiting under load) returns "malformed stat" and fails the whole scan, even when that task is unrelated to every measured group. Seen once in a full validation run (a launched sleeper became unmeasurable mid-test); retained logs and reruns otherwise pass. Both editions still propagate the parse error before the membership check; existing malformed tests cover only the group leader's own stat, which must keep erroring.

# Design

In both editions' scans (Rust KernelSource::consider, Python _consider), treat an unparsable stat like a gone task and skip it, after re-checking the pid is gone or the text is empty. Keep "malformed stat" for the group leader's pidfd-bound stat, where it is a real failure. Rust and Python change together with identical refusal texts.

Narrowed 2026-12-02, once the cause was found (Notes): treat as gone ONLY the record the kernel prints for a task reaped mid-read. That is ppid 0, pgrp -1 and session -1, with a valid pid, name and state, classified as "task released while its stat was read". Every other record that does not parse stays "malformed stat", in every path. The scan skips a released task as it skips ENOENT/ESRCH. A new pair reports it as ESRCH (gone). A held pair's recheck reads it as gone (the member is no longer valid). The owner's authentication calls it "owner dead" only once the owner's pidfd says it has exited. A living owner prints the same record in one race: a non-leader thread's exec releases the old leader mid-read. So a living owner's stat is read once more, and a second released read while it still lives is the transient "owner stat released while the owner lived" (cold review, 2026-12-03). Both editions change together, with identical texts and test names, on the kernel's exact text.

# Acceptance Criteria

Corrected 2026-12-03 to the narrowed design. The first version asked that an empty or garbage stat let the measurement succeed; under the narrowed design both stay failures.

- Both editions classify the kernel's released record (ppid 0, pgrp -1, session -1, with a valid pid, name and state) as "task released while its stat was read", with identical texts and test names. A negative group under a living parent, an empty stat and garbage all stay "malformed stat".
- A scan skips a released task, as it skips ENOENT/ESRCH. A new pair reports it as gone (ESRCH). A held pair's recheck counts it no longer valid. Garbage still fails each of these paths. The test is each_stat_read_treats_a_released_task_as_gone_and_garbage_as_a_failure.
- The owner's authentication says "owner dead" for a released stat only once the owner's pidfd has exited. A living owner's stat is read once more, and a second released read while it lives is "owner stat released while the owner lived". The test is a_released_owner_stat_is_a_dead_owner_only_once_its_pidfd_has_exited.
- The leader-malformed case still returns unavailable.
- The live stall test stays live; no assertion is loosened.

# Notes

[watermelon-full-preview] Filed from GitHub #230 proccpu-malformed-stat-skip (https://github.com/rrnewton/agent-utils/issues/230) during Request 098 triage. Remedy until fixed is rerunning the affected node. Distinct from #1597 proccpu-breach-breakdown (over-charging, not scan aborts).

2026-12-01 (cl-flaketriage): this form went red in the gates' `rust.dagrun.test` step on an unrelated tree: `called Result::unwrap() on an Err value: Unavailable("malformed stat")` on db4ceb4e (2026-11-28), and `proccpu::tests::native_public_compatibility_and_unusual_comm` FAILED in a recovered excerpt of 9f616b04's gate (2026-11-25). The step's known-red entry (#2170) is dropped in #2536's migration, so these reds are no longer labelled known-red. The step's other recent reds are #2652.

2026-12-02 (cl-flaketriage), the cause, from the kernel source (fs/proc/array.c `do_task_stat`, kernel/exit.c `__exit_signal`):

- The scan reads the stat of every process on the host.
- `proc_single_show` finds the task with `get_pid_task`. If the task is reaped before `do_task_stat` locks its signal handlers, `lock_task_sighand` fails, because `__exit_signal` sets `tsk->sighand` to NULL right after unhashing it.
- The record is then printed with ppid, pgrp and session at their defaults, `0 -1 -1`. Both editions parse pgrp and session as non-negative, so they refused the record as "malformed stat" and failed the whole snapshot.
- It is not an empty or truncated read, which this issue first guessed. `seq_read_iter` returns a record of 1 KiB or less whole, and a later read at its end offset meets EOF without printing the record again.
- Real use can hit it on any busy host, so it is a product bug, not a test fixture problem.

Today's sighting: `proccpu::tests::an_off_cpu_stall_does_not_use_up_the_scan_budget` panicked at testrun-core/src/proccpu.rs:1432, `Unavailable("malformed stat")`, in #2727's gate (head 8ba444ffd, 2026-12-02 about 6:28 PM ET). It was filed as #2737, now closed as a duplicate of this issue.

The fix is written test-first on branch cl-flaketriage/2737, not yet run (cargo and pytest wait on the disk floor). The live stall test stays live.

It touches a safety consumer: the owner's authentication, which the gate's dagrun box relies on, now maps a released leader to "owner dead". So the fix gets a cold review before its gate.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: landed on main as 419f439ca through 6b61cc06a, six commits, replayed onto a newer main. The change's files are identical to the gated tree ab31375c8, which passed a full gate (376 steps, none failed or incomplete). Each test was written first. The released-record tests failed on their test-first commits ("malformed stat" where "task released while its stat was read" was expected), and the owner test failed on its own (a verdict without a pidfd poll). All pass on the fix in both editions. The cold review was READY with no MUSTs. Its SHOULD, that a living owner can print the released form during a non-leader exec, is folded in (Design), along with this Acceptance Criteria correction. The same race in the scan path skips that task for one snapshot instead of failing the snapshot. That was accepted as is.
