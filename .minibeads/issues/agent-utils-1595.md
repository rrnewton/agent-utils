---
title: 'proccpu-malformed-stat-skip: an unparsable stat for an unrelated task must not fail the whole CPU scan'
status: open
priority: 2
issue_type: bug
external_ref: gh-230
created_at: 2026-11-15T17:47:04.000000000+00:00
updated_at: 2026-12-02T18:41:00-05:00
---

# Description

ProcessGroupCpu measurement scans procfs for group members. A stat read that succeeds but does not parse (for example an empty or truncated read of a task exiting under load) returns "malformed stat" and fails the whole scan, even when that task is unrelated to every measured group. Seen once in a full validation run (a launched sleeper became unmeasurable mid-test); retained logs and reruns otherwise pass. Both editions still propagate the parse error before the membership check; existing malformed tests cover only the group leader's own stat, which must keep erroring.

# Design

In both editions' scans (Rust KernelSource::consider, Python _consider), treat an unparsable stat like a gone task and skip it, after re-checking the pid is gone or the text is empty. Keep "malformed stat" for the group leader's pidfd-bound stat, where it is a real failure. Rust and Python change together with identical refusal texts.

Narrowed 2026-12-02, once the cause was found (Notes): treat as gone ONLY the record the kernel prints for a task reaped mid-read. That is ppid 0, pgrp -1 and session -1, with a valid pid, name and state, classified as "task released while its stat was read". Every other record that does not parse stays "malformed stat", in every path. The scan skips a released task as it skips ENOENT/ESRCH. A new pair reports it as ESRCH (gone). A held pair's recheck reads it as gone (the member is no longer valid). The owner's authentication maps it to "owner dead". Both editions change together, with identical texts and test names, on the kernel's exact text.

# Acceptance Criteria

- Unit fixtures feed an empty and a garbage stat for an unrelated pid beside a valid group member and the measurement succeeds (both editions, shared corpus where applicable).
- The leader-malformed case still returns unavailable.
- A group member (non-leader) with a malformed stat is handled by whichever rule the design states, with a test naming it.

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
