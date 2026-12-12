---
title: 'stop-grace-test-wallclock: the stop-marker grace test waits a fixed 5 s for the runner to exit, so it times out under host load'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- test-robustness
- hot-host
created_at: 2026-11-28T21:47:00-05:00
updated_at: 2026-11-28T21:47:00-05:00
---

# Description

`py/agentctl/foreign/tests/test_agent_runner.py::test_stop_marker_preserves_active_turn_grace_period` failed in the nightly main-tip gate on main 0dbaf822 (gate run 1795917684887229014-fc661bfe, step `python.agentctl.shard-1`, 2026-11-28). The rest of the shard passed: "1 failed, 1458 passed, 1460 deselected in 614.01s". The failure text:

    E           subprocess.TimeoutExpired: Command '['<python3>', '<checkout>/py/agentctl/foreign/agent_runner.py', 'grace']' timed out after 5 seconds

It was raised at `stdout, stderr = runner.communicate(timeout=5)`, the line after the test touches the fake harness's `.finish` marker.

The test checks that a stop marker lets the active turn finish. It starts a runner with a fake harness that waits for a `.finish` file, touches the stop marker, sleeps 0.15 s and asserts that the runner is still running, then touches `.finish` and gives the runner a fixed 5 s to write the last message and exit. On a busy host the runner's harness watchdog, its harness sweep and the interpreter's own exit can take longer than 5 s, so the test fails on wall-clock time and finds no fault in the code. The same file already has a generous hang backstop, `_HANG_TIMEOUT_S = 300`, which its other runner waits use.

This breaks the owner's hot-machine rule (rule 346: no wall-clock budgets in gating checks). The test is disabled from gating with `@pytest.mark.load_quarantine(issue="#2539", ...)` until it is condition-based. It can still be run with `AGENTCTL_INCLUDE_QUARANTINED=1` or `-m load_quarantine`.

# Design

- Wait on the condition, not on a fixed time: wait for the runner's exit with `runner.communicate(timeout=_HANG_TIMEOUT_S)`, which is only a hang backstop. Do the same in the `finally` block's `communicate(timeout=5)`, which runs after `terminate_runner`.
- Replace the 0.15 s sleep and the `runner.poll() is None` check with an event. Wait until the runner has seen the stop marker (for example, a runner log or event line written when it sees STOP while a turn is active, or the harness still holding `.ready` with no `.finish` and no exit), then assert that it is still running. The check must not depend on how long the host takes to schedule the runner.
- Keep what the test judges: the turn that was active when STOP arrived finishes and writes "finished within grace", and the runner exits 0.
- Remove the `load_quarantine` marker in the same change.

# Acceptance Criteria

- The test has no fixed wall-clock wait shorter than the file's hang backstop.
- It passes 10 times in a row at host load1 >= 237 (75% of 316 hardware threads), with load1 recorded for each run.
- The `load_quarantine` marker is removed and the case runs in `python.agentctl` again.

# Notes

Filed by `cl-rule346` at the lead coordinator's request (2026-11-28; number pre-assigned), from the nightly main-tip gate on 0dbaf822. Related: #1403 (the agentctl load-quarantine mechanism), #2499 and #1252 (the other wall-clock tests disabled from the same gate).

[spacecraft-preview] 2026-12-12: quarantine removed, hang backstop, no sleep. Passes load about 45; hot runs remain, open.
