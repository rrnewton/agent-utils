---
title: 'agentctl-lib-tests-parallel-flake: three library tests fail only in a full parallel run and pass solo'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-29T20:35:00-05:00
updated_at: 2026-11-29T20:35:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. Three `rs/agentctl` library tests fail in a full parallel run and all pass solo (verified solo on 2026-11-29):

- `headless::wrapper::tests::interrupt_with_a_message_makes_it_the_next_turn` fails with a later-echoed message: the interrupt message is not the next turn when the test looks.
- `subagents::tests::lock_rank::a_send_whose_pane_never_becomes_ready_gives_up_at_its_deadline_and_releases_every_lock` fails with the hard-deadline-ready message still pending, cancelled while waiting for a lock of queue: the send is cancelled at its deadline before the lock it waits for is released.
- `subagents::tests::muse_followup::a_watchers_drain_types_a_queued_prompt_into_a_busy_muse` fails with the send deadline passed and the lock of queue held for the drain's 29.999 s lock bound: the drain holds its lock for its full bound while the queued send's deadline expires.

The common shape is a wall-clock deadline or lock bound deciding the verdict while parallel load stretches the schedule past it. Scope check: #2563 covers two `chat_service` tests only, and none of these three, so this issue stands alone. Unassigned.

# Design

- For each test, find the timing assumption: a fixed deadline, a fixed lock bound, or an assertion read before the asynchronous work (echo, lock release, drain) has observably completed.
- Wait on the condition itself with a generous hang backstop: the message echoed, every lock released, the queued prompt typed. The backstop only reports a hang; it never decides the verdict.
- Where a deadline is the product behaviour under test, drive it with the test's own clock or an explicit signal rather than host wall time, as neighbouring tests do.
- If a test cannot be made condition-based promptly, disable only that test with `#[ignore]` naming this issue and the condition-based replacement, and keep this issue open for its return.

# Acceptance Criteria

- All three tests pass repeatedly in a full parallel library run (5x unloaded and 5x under CPUQuota 25%, and on a hot host at load1 >= 237 where available) with load1 recorded per run in Notes.
- No verdict in these tests is decided by a fixed wall-clock deadline or lock bound racing parallel load; remaining durations are hang backstops only.
- The behaviours the tests are named for (an interrupt message becomes the next turn; a send to a never-ready pane gives up and releases every lock; a watcher drain types a queued prompt into a busy session) stay asserted.

# Notes

Filed 2026-11-29 from the daily follow-through check; the lane that found it has ended. Related: #2563 (chat_service load flakes, checked and not overlapping), #2550, owner rule 346.
