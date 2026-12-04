---
title: 'agentctl-chat-sigterm-adapter-pidfile-deadline: the chat SIGTERM test gives its event adapter 5 s of wall clock to start and write its pid file'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-12-03T08:43:00-05:00
updated_at: 2026-12-03T21:01:00-05:00
closed_at: 2026-12-03T21:01:00-05:00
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

Evidence before the gate, 2026-12-03, the test alone in a no-new-privileges wrapper, each round in its own user scope with a CPU quota. The current file (main) failed `assert pidfile.exists()` at its 5 s deadline in 1 of 3 rounds at 10% and 3 of 3 at 5%. The fixed file passed 10 of 10 at 10% and 3 of 3 at 5%; its rounds at 5% took 15-18 s, well past the old deadline. The whole file passed with the fix (5 tests). load1 per round, start/end: current at 10%: 166/173 passed, 173/170 passed, 170/166 failed; current at 5%: 166/162, 162/161, 161/170, all failed; fixed at 10%: 170/168, 168/164, 164/164, 164/160, 160/159, 159/159, 159/156, 156/158, 158/162, 162/166; fixed at 5%: 166/158, 158/168, 168/168. mypy with the repository's strict flags: no issues in the file.

A first set of local rounds was void and is not counted above. The bridge binds its wake socket at `state/.wake.sock` under the test's `tmp_path`, and a long local `--basetemp` pushed that path past the 108-byte Unix socket limit. The bridge then exited at once with `OSError: AF_UNIX path too long`, before the adapter wrote its pid file, so the current and fixed files both failed at the same assert, with or without a quota. Gate shards use short basetemps for exactly this reason (#2383), so gates never hit it. Run this test locally under a short `--basetemp`.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: landed on main as b636e20a7 (the test) and 1f94bcd52 (these Notes). They replay the gated commit 0ab6d4716, and the change's files are identical to it. That commit passed its gate: 61 steps, none failed, incomplete or known-red. `python.agentctl.shard-0`, where the two reds were, passed with 1465 tests, as did shard-1. All four waits in the test now end on their condition. `HANG_BACKSTOP_S = 120.0` only ends a hang, and every assertion is unchanged. All three Acceptance Criteria hold:
- no fixed wall-clock deadline is left except the backstop;
- the current file failed under a CPU quota while the fixed file passed 10 of 10;
- the rest of the file passes unchanged.
