---
title: 'chat-input-bounded-write-test-race: test_subscription_write_is_bounded_if_command_never_reads_stdin reads an empty pidfile (int('''')) and asserts a 3 s wall-clock bound, so it goes red under load'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- tests
- hot-host
created_at: 2026-11-28T12:18:00-05:00
updated_at: 2026-11-29T00:20:00-05:00
---

# Description

`python.agentctl.shard-0` went red in several gates on 2026-11-28 on one test, on heads that do not touch agentctl:

    py/tests/test_agentctl_chat_input.py::test_subscription_write_is_bounded_if_command_never_reads_stdin
    ValueError: invalid literal for int() with base 10: ''   (the final pidfile read, line 415)

Seen on gate heads 7582169c, 97fb290d and 2641a31f. A triage of the last 48 hours counted 6 red heads for this test. Solo reruns of the step passed on 97fb290d (1:28 PM ET) and 2641a31f (2:45 PM ET).

The test starts `EventCommandStream` with a child program that writes its own PID to a file and then sleeps 60 s without reading stdin. The 512 KiB subscription request cannot be written, so the stream must give up at `start_timeout=0.5` with `subscription_timeout` and stop the child. The test then asserts:

    assert time.monotonic() - start < 3
    assert pidfile.exists()
    assert _gone(int(pidfile.read_text()))

Under load the child is stopped at the 0.5 s start timeout after Python's `write_text` has created the pidfile but before it has written the digits, so the read is empty. If the child is stopped earlier, `pidfile.exists()` fails instead. The `< 3` s elapsed check is a wall-clock pass/fail budget (owner rule 346).

The product behaviour under test, a bounded subscription write against a command that never reads, is not in question: the stream did time out and stop the child each time.

# Design

- Learn the child's identity from something that is complete when observed: the child writes its PID to a temporary name and renames it into place, and the test checks `_gone` only for a PID it actually read. If the child was stopped before it wrote, the test can still prove it gone through the stream's own process handle or the exception's details, if `EventCommandStream` exposes them (not checked).
- Replace `elapsed < 3` with a hang backstop well above the start timeout and below the child's own 60 s sleep, so the test shows the write was bounded without timing it at a fixed threshold.
- Keep `start_timeout=0.5` as the product setting under test; the test must not depend on the child reaching any point within it.

# Acceptance Criteria

- The test never parses an empty or partial pidfile, and it passes when the child is stopped before it writes anything.
- No wall-clock pass/fail budget beyond a generous hang backstop (owner rule 346).
- The test passes 20 of 20 runs with host load1 at or above 237 (75% of 316 hardware threads), recorded with the load per run. If it cannot be made robust quickly, it is disabled with a reference to this issue until it is.

# Notes

Reported 2026-11-28 from the #2465 gate on 7582169c (12:18 PM ET) as an off-path red; number allocated by the lead coordinator the same hour, unassigned. Seen again in the #2458 and #2484 gates the same afternoon.

- Related: #2447 (the same exists-before-written pidfile race in run-agent-prompt's signal test).

[spacecraft-preview] 2026-12-12: atomic pidfile, absent allowed, 300s hang backstop below child sleep. Five runs pass at load about 34; 20 above 237 remain, open.
