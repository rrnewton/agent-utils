---
title: 'wrkslots-recovery-worker-identity-without-proc: crash recovery finds a surviving privileged worker by walking every /proc/PID/cmdline; replace the walk with a lifetime lock or a per-launch cgroup'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- reclamation
- recovery
created_at: 2026-11-28T17:16:00-05:00
updated_at: 2026-11-29T00:15:00-05:00
---

# Description

#2392 (validate unit-proof teardown) removes every `/proc` enumeration from normal slot removal, following the owner's direction against scans of all of `/proc` (quoted in #2392). One enumeration is left, in crash recovery only. It runs after an interrupted removal, to find a privileged worker (the child of `sudo -n`) that outlived its wrapper before recovery acts. This is the #2392 reviewer's N1/R1 protection: without it, a root worker that survived a killed `sudo` would go undetected, and recovery would act under it.

Where it lives (on #2392's branch, not on main as of ab345c7c): `_op_alive` in `py/wrkslots/supervise.py` decides "alive", "gone" or "indeterminate" for each recorded helper:
- another boot id: gone; an unknown boot: indeterminate;
- the bound wrapper pid is live with its recorded start time (`_wrapper_state`, one targeted `/proc/PID/stat` read): alive;
- otherwise it calls `_proc_command_lines()`, which runs `os.scandir` over `/proc` and reads every numeric entry's `cmdline` (with bounded re-reads of empty ones). The helper is alive if any argv carries its launch token, or equals its recorded privileged argv with or without `sudo -n`. It is indeterminate if any argv was unreadable, and gone otherwise.

On 2026-11-28 at 5:17 PM ET the consumer's lead accepted keeping this walk as a named, recovery-only exception, provided the owner's question about #2392 says so plainly. The wording posted to the owner was: "normal removal reads no /proc; crash recovery keeps one process walk until #2519". This issue retires that exception.

The other `/proc` reads on that route are targeted reads of one recorded pid's `stat` and this process's own files (`/proc/self/mountinfo`, `boot_id`, `loadavg`). The consumer's lead agreed that those are not scans, so they are out of scope here.

# Design

Two candidates. The consumer's lead said either one retires the walk and left the choice to agent-utils.

A. **Lifetime lock** (the consumer's lead's suggestion). As its first act, the privileged worker opens a per-run lock file named in the helper record and takes an exclusive `flock`, holding it until it exits. The kernel releases the lock when the worker dies, whatever happened to its wrapper. Recovery treats a failed non-blocking exclusive `flock` on that file as "alive" and refuses to act. No `/proc` reads, and no delegated cgroup subtree.
   - Points to settle in the design: `sudo` closes inherited descriptors by default, so the worker must open and lock the file itself. That leaves a window between the launch and the lock. One way to close it: recovery itself takes the lock (non-blocking) and holds it, or writes a recorded tombstone, before acting. A late worker that then cannot take the lock, or finds the tombstone, exits without doing anything.
   - A descendant that inherits the locked descriptor keeps the lock held. That errs on the side of "alive", which is the safe direction.
   - The lock file lives in wrkslots' own state, owned by the user, and is created before the launch.

B. **Per-launch cgroup.** Each privileged launch runs in its own cgroup, and liveness means the cgroup is populated (`cgroup.events`). This needs a check that the user manager delegates a writable subtree on the host, and placement of a root process into it. It has more moving parts than A.

Either way: keep the boot-id rule (another boot means gone), keep "indeterminate" as a refusal, and keep the bound-wrapper fast path. The #2392 reviewer reviews the chosen design before code, since it replaces their N1/R1 mechanism.

# Acceptance Criteria

- Crash recovery makes no enumeration of `/proc`. A test runs recovery with a fake `/proc` root whose directory listing raises, and recovery still decides correctly.
- Test (real processes, no root): wrapper killed, worker still running. Recovery reports the worker alive and refuses to act.
- Test: worker exited. Recovery reports it gone and proceeds.
- Test for design A: a worker that starts after recovery has fenced the run exits without acting.
- A record from another boot is still "gone". An unreadable or missing identity is still "indeterminate", and recovery still refuses.
- The #2392 reviewer signs off. The user guide's description of recovery no longer mentions a process walk.

# Notes

Allocated 2026-11-28 by the lead coordinator during #2392's review, from the lane's scope question about "no /proc anywhere on the unit-proof route". The cgroup design (B) came first, and the consumer's lead proposed the lifetime lock (A) the same evening. This issue depends on #2392 landing, because the code it replaces exists only on #2392's branch today. Related: #2392, #2376 (the same-user process census), #1883.
