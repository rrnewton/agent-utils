---
title: 'agentctl-chat-sigterm-adapter-pidfile-deadline: the chat SIGTERM test gives its event adapter 5 s of wall clock to start and write its pid file'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-12-03T08:43:00-05:00
updated_at: 2026-12-03T08:43:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `python.agentctl.shard-0` failed twice on 2026-12-01, on gates of heads c3d015b442 and ceff251575, in `py/tests/test_agentctl_chat_lifecycle.py::test_sigterm_stops_real_event_adapter_and_descendant_and_releases_owner`, both times at `assert pidfile.exists()`.

The test starts a bridge process (a fresh python that imports `agentctl.chat` and sets up a bridge). The bridge spawns a real event adapter, another python, which starts a sleeper child and writes both pids to `adapter-pids.json`. The test waits for that file with a fixed 5 s wall-clock deadline (`deadline = time.monotonic() + 5`), and at gate load the chain took longer.

The adapter already publishes the file atomically (`adapter-pids.pending`, then `replace`), so the read cannot tear. The red is the deadline alone.

The same test has three more wall-clock verdicts: `process.communicate(timeout=5)` after SIGTERM, a 2 s wait for both pids to be gone, and `process.wait(timeout=2)` in its cleanup. The product is not in question.

# Design

- Every wait in the test becomes a condition wait bounded only by a hang backstop (`HANG_BACKSTOP_S = 120.0`, as other test files define it). The pid-file wait still ends early if the bridge process exits.
- Every assertion stays as it is: both pids alive before SIGTERM, a clean exit 0, both pids gone after, and the run lock free.

# Acceptance Criteria

- No fixed wall-clock deadline is left in the test except the hang backstop.
- An old-file red under a CPU quota: run starved in a CPU-quota scope, the current file fails `assert pidfile.exists()` at its 5 s deadline, and the fixed file passes 10 of 10 rounds the same way. Record the quota and load1 per round in Notes.
- The rest of `test_agentctl_chat_lifecycle.py` passes unchanged.

# Notes

Filed 2026-12-03 by cl-flaketriage for coordb; the number is from coordb. Found in the frequent-red-steps triage of 2026-12-03. Related: #2680 (the same family of fixed test deadlines), owner rule 346.
