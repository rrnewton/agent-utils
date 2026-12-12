---
title: 'agentctl-process-children-leader-only: when the task children file exists, process_children reads only the leader thread file and misses children forked by other threads'
status: closed
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
- services
created_at: 2026-11-27T00:40:00-05:00
updated_at: 2026-11-29T00:17:00-05:00
---

# Description

`process_children_at` in `rs/agentctl/src/services/host.rs` lists a process's direct children. It reads `/proc/PID/task/PID/children`, the **leader thread's** file only. On a kernel with `CONFIG_PROC_CHILDREN`, each thread has its own `children` file listing the children that thread forked. A child forked by a non-leader thread appears only in that thread's file, so the function misses it.

Kernels without the children file are already handled. 3973ccbe (2026-11-24, #2227) falls back to a parent-pid scan of every `/proc/PID/stat` when the file is absent, and returns `None` (unknown) rather than an empty list when neither source can be read. The parent-pid scan sees every child whichever thread forked it, so hosts without the file are not affected.

Callers on main:
- `services/refresh.rs`: the decision path that checks whether the service's main process has a child running the expected binary. A `None` there is fatal ("could not be determined"). A missed child produces a wrong "not running X" answer instead of an error.
- `services.rs`: the `services list` display only.

Reported by the consumer's lead on 2026-11-27 from a reading of an older pinned build. The other parts of that report were already fixed on main by 3973ccbe.

# Design

- When the children file exists, read the `children` file of **every** task under `/proc/PID/task/` and return the union. Or always use the parent-pid scan, which is total. Either way the answer covers every thread.
- Fail closed: if the task directory can't be listed, or any task's file is unreadable for a reason other than the task exiting, return `None`, never a partial list.
- Keep the shared stat parser for the parent-pid path.

# Acceptance Criteria

- Test with a fake `/proc`: a process with two tasks whose children files list different children returns both children.
- Test: an unreadable task children file (not NotFound) returns `None`.
- The existing fallback and children-file tests still pass.

# Notes

Low priority. No current host is known to be affected. On the host where this was reported, the kernel has no children file, so the parent-pid scan is used. Related: #2227 (the fallback, landed 3973ccbe).

[spacecraft-preview] Closed. Every task children file unioned, exited skipped, other unreadable None.
