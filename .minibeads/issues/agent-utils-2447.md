---
title: 'run-agent-prompt-grandchild-pid-race: test_signal_stops_harness_and_cleans_temp reads grandchild.pid once it exists, before its content is written, and fails with int('''') under load'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- run-agent-prompt
- tests
- hot-host
created_at: 2026-11-28T03:09:00-05:00
updated_at: 2026-11-29T00:20:00-05:00
---

# Description

`python.run-agent-prompt.test` was red in the full gate on 04516726 (2026-11-28, 2:19-3:06 AM ET, a chat-bridge change that touches nothing in run-agent-prompt):

    tests/test_run_agent_prompt.py::test_signal_stops_harness_and_cleans_temp[2-130]
    ValueError: invalid literal for int() with base 10: ''

The test (`py/tests/test_run_agent_prompt.py`, `test_signal_stops_harness_and_cleans_temp`, parametrized over SIGINT, SIGTERM and SIGHUP) starts `run_agent_prompt` with a fake Muse harness in `timeout` mode. The fake starts a sleeping grandchild and writes its PID with `(here / "grandchild.pid").write_text(str(child.pid))`. The test polls until `pid_file.exists()`, then reads it once:

    grandchild = int(pid_file.read_text(encoding="utf-8"))

`write_text` creates the file first and writes the digits after, so on a busy host the test can see the file in between and read an empty string. The failure is in the test's handshake, not in the wrapper's signal handling or temp cleanup.

The same wait also has a fixed 10 s wall-clock limit for the fake to start ("fake harness did not start"), which is the same owner-rule-346 shape.

The step was waived for that gate (liaison 1146) as a file-exists-versus-content race under load. It is red in 1 row of the gate ledger so far.

# Design

- Make the handshake carry a complete value: the fake writes the PID to a temporary name in the same directory and renames it into place (`os.replace`), so the file appears only with its content. Alternatively the test waits for a non-empty, parseable file instead of mere existence. The rename is the smaller change and keeps the other `*.pid` handshakes in the same fake (`answer-holder.pid`, `stray.pid`, `pipe-holder.pid`) consistent; apply it to all of them.
- Replace the 10 s start deadline with a condition wait plus a generous hang backstop (owner rule 346): the wait already ends early if the wrapper exits.
- Leave the assertions on the wrapper's behaviour as they are (exit code 128+signal, empty stdout, no `run-agent-prompt-*` temp left, grandchild dead).

# Acceptance Criteria

- The fake harness's PID files appear only with their full content (atomic rename), or the test waits for parseable content; a test of the handshake shows an empty file is never parsed.
- No wall-clock pass/fail budget in the test; the start wait is a condition with a hang backstop.
- The test passes 20 of 20 runs with host load1 at or above 237 (75% of 316 hardware threads), recorded with the load per run.

# Notes

Filed at the liaison's request (1146, 2026-11-28), from the 04516726 gate's red-step triage. Allocated 2026-11-28 3:09 AM ET.

- Only the [2-130] (SIGINT) case was seen failing; the race applies to all three parameters.
- The neighbouring `test_timeout_kills_the_whole_group_and_next_harness_wins` reads the same `grandchild.pid` after the run, but its fake is killed at a 3 s harness timeout, so on a slow host the file can be missing or empty there too; it also asserts `time.monotonic() - started < 15`. Not seen failing yet; fix it in the same change.

[spacecraft-preview] 2026-12-12: all fake pid files publish by atomic rename, start/dead waits are hang backstops, elapsed budgets removed, timeout fake gets 10s. Six focused tests pass at load about 34; 20 runs above 237 remain, so open. The timeout test's missing-pid window is only widened, not eliminated.
