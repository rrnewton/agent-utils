---
title: 'dagrun-final-cpu-read-timing: the final cpu.stat read of a step happens before its cgroup is empty, and the two engines parse a malformed cpu.stat differently'
status: open
priority: 3
issue_type: bug
labels:
- dagrun
- journal
created_at: 2026-11-28T18:56:00-05:00
updated_at: 2026-11-28T18:56:00-05:00
---

# Description

Found by the cold code review of #2514. Both points predate #2514, and they apply to `cpu_usage_usec` just as much as to the new `cpu_user_usec` and `cpu_system_usec`.

- **The final read is not after the cgroup is empty.** At step end, both schedulers wait for the step's leader process, reap the rest, and then read the step cgroup's `cpu.stat` once for the `step_end` record. Teardown follows that read. The reap writes `cgroup.kill`, but nothing waits for the cgroup to report `populated 0`.
  - A member process still exiting is charged to `cpu.stat` only when it exits. So for a step that left descendants behind, or was killed, all three counters can still be growing when they are read.
  - A normal step whose processes all exited before the leader wait is unaffected.
  - The code comments call these values the last CPU figures that will ever exist for the step, which is more than is guaranteed.
  - User + system still reconciles with usage, because all three come from the same read.
- **A malformed cpu.stat is handled differently.**
  - The Python reader parses every line in one comprehension. One malformed or blank line makes the whole map absent, so every `cpu_*` key is dropped, usage included. Python's `int()` also accepts digit separators such as `1_000`.
  - The Rust reader skips a malformed line and keeps the rest, and it rejects `1_000`.
  - A real kernel is not expected to write such lines, but the engines are meant to behave identically.

# Design

- Before the final `cpu.stat` read, wait a bounded time for the step cgroup's `cgroup.events` to report `populated 0`, in both engines. If the bound passes, read anyway and say in the record that the figures may be incomplete. Otherwise, narrow the comments so they claim only what is guaranteed.
- One rule for malformed `cpu.stat` lines in both engines (skip the line and keep the rest), with the same accepted number syntax. Add a test in each engine with the same malformed input.

# Acceptance Criteria

- A step that leaves a busy descendant gets `step_end` CPU figures read only after its cgroup is empty, or the record says they may be incomplete. A test covers this in each engine with a fixture cgroup.
- The same malformed `cpu.stat` gives the same journal keys in both engines; a test in each engine proves it.
- No wall-clock budget in the tests (owner rule 346).

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned).
Related: #2514 (the review that found these).

[galaxy mu-shadow] 2026-12-18 audit: Malformed-line parity is fixed. Waiting for populated 0 in both engines remains separate because it changes teardown timing.
