---
title: 'vibe-talk-startup-child-exit-budget: startup tests deadlock on an 8 KiB pipe nobody reads until exit'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
created_at: 2026-12-09T17:56:00Z
updated_at: 2026-12-09T17:56:00Z
closed_at: 2026-12-09T17:56:00Z
---

# Description

[spacecraft_v1_preview_int] In full parallel debug integration runs on devbig030 (2026-12-09, load1 24-105), the startup tests that run the real binary red as if the server never refused: `an_unreachable_channel_stops_the_server_from_starting` and `an_unusable_app_name_stops_the_server_and_a_usable_one_is_announced` killed at their 20 s budget, `the_binary_always_opens_the_message_cache_honours_a_pending_erase_and_refuses_enabled_false` at 30 s. The captured output showed each child printing its refusal immediately. It also reproduced with only those three tests running, and on clean main in both control runs, so it is not the #2980 vibe-talk-at-once-tests-parallel-load class and not a load budget to lengthen.

The cause is a pipe deadlock. This host's pipes hold 8 KiB. A refusal with a backtrace (`RUST_LIB_BACKTRACE=1` in the environment) writes more than that to stderr before the process can exit, and `wait_for_exit` read the pipes only after exit, so the child slept in `anon_pipe_write` — measured directly on the hung children, one thread, that wchan — until the test killed a process that had already refused. Whether it red depended on whether that run's backtrace crossed 8 KiB, which is why it looked load-dependent. Outside the harness, where the runner reads the pipes, the same children exit in 0.06-0.17 s, alone, 32 at once, and 128 at once; backtrace symbolisation costs about 40 ms, and worker-thread count changes nothing.

# Design

`wait_for_exit` in `tests/startup.rs` drains both pipes on reader threads while it waits, when it still holds them, and returns each stream with the status. Callers that already took the pipes (`spawn_probing`, `run_until_listening`, the skip test) keep reading their own channels. No budget changes, no backtrace suppression: the refusal text the tests assert is the whole text, not the first 8 KiB of it.

# Acceptance Criteria

- The three startup tests pass repeatedly together, the combination that reproduced the hang.
- No startup red in repeated full parallel integration runs, with the host load recorded.
- A clean-main control shows the reds without the fix.

# Notes

Resolution: this change. Control on clean main 32b108ded4: both full runs red the startup tests, and the three-test combination reproduced it (including the `anon_pipe_write` diagnostic). With the drain: the three together 20/20, and no startup red in the full parallel runs that followed, whose only reds were the then-unlanded #2980 vibe-talk-at-once-tests-parallel-load trio. Filed and closed together; the number was the lead's.
