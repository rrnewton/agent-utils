---
title: 'agentctl-lib-tests-parallel-flake: three library tests fail only in a full parallel run and pass solo'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-29T20:35:00-05:00
updated_at: 2026-11-30T13:16:00-05:00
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

## Resolution

Fixed in f2e390415 (2026-11-30, cl-flaketriage). It landed as f065eba48 replayed onto main. The change's five files are identical to the gated ones; the trees differ only by main's other commits:

    $ git rev-parse f065eba48:rs/agentctl/src/agent.rs f2e390415:rs/agentctl/src/agent.rs
    c9e04f6c8fb06683c82fd76361dcb20650bed44d
    c9e04f6c8fb06683c82fd76361dcb20650bed44d
    $ git rev-parse f065eba48:rs/agentctl/src/headless/wrapper/tests.rs f2e390415:rs/agentctl/src/headless/wrapper/tests.rs
    79000351fbcb68c0acbc76c3e42fa7e02ba977fb
    79000351fbcb68c0acbc76c3e42fa7e02ba977fb
    $ git rev-parse f065eba48:rs/agentctl/src/subagents.rs f2e390415:rs/agentctl/src/subagents.rs
    7658f21ac83de7fe3f8def8704e21fec78d64927
    7658f21ac83de7fe3f8def8704e21fec78d64927
    $ git rev-parse f065eba48:rs/agentctl/src/subagents/tests/lock_rank.rs f2e390415:rs/agentctl/src/subagents/tests/lock_rank.rs
    fa6a6afebd0469c89c161de0ece8c11c0f4c4e48
    fa6a6afebd0469c89c161de0ece8c11c0f4c4e48
    $ git rev-parse f065eba48:rs/agentctl/src/subagents/tests/muse_followup.rs f2e390415:rs/agentctl/src/subagents/tests/muse_followup.rs
    ad5e1a67c040a6cde942a4519f961780f0363980
    ad5e1a67c040a6cde942a4519f961780f0363980

Gate pass on f065eba48: 54 path-selected steps, no failed, incomplete or known-red step. `rust.agentctl.test` passed (3274 cases, 3272 passed, 0 failed), and the three tests and the new unit test ran ok there.

- `lock_rank::a_send_whose_pane_never_becomes_ready_gives_up_at_its_deadline_and_releases_every_lock` and `muse_followup::a_watchers_drain_types_a_queued_prompt_into_a_busy_muse`. Cause: every `subagents` test `Fixture` launches on the fake pane `owned`, and in `cfg(test)` every test in the process shares one target-lock root. So these tests queued on one flock behind unrelated tests, and their deadlines ran out there. Shown without code changes: the lock_rank test alone in its own process, while the other 2,273 library tests ran, passed 2733 of 2733; among the 882 `subagents` tests in one process it failed 3 of 3. Fix: `Fixture::use_pane` gives these two tests panes of their own (the default stays `owned`). The lock_rank test asserts behaviour, not one phase's wording: it drops "holding no lock", which only the lock-free wait between probes adds, and its elapsed bound is a hang backstop (under a third of the 900 s readiness timeout), not a speed budget.
- `headless::wrapper::tests::interrupt_with_a_message_makes_it_the_next_turn`. Cause: it waited for the queued item to be Processed, which the wrapper sets at the harness's "started", and then required the item's echo, which comes later. Fix: it waits for the echo event, and requires that the interrupt, not the fake tool's own backstop, ended the slow turn. That backstop is now 120 s (was 20 s), past every fixture wait.
- In the same change: a drain cancelled, or out of its lock bound, while another sender held the pane's host-wide target lock blamed "a lock of queue <path>", which nobody held. It now names "the pane's host-wide target lock". `LOCK_BOUND_HELD` stays in the text, so retry behaviour is unchanged. A new unit test pins both wordings, with the holder on another thread (`#1723`).
- Acceptance on f065eba48 (release build as the gate step builds it, TMPDIR in a fresh `/dev/shm` directory): 5 full library runs at the default 316 test threads, 5 under CPUQuota 3200% and 2 under 800% (32 and 8 CPUs; this criterion asked for 25%), and 5 runs of the `subagents::` tests alone. load1 ran 166 to 299; in 7 runs it was at least 237 at both start and end. The interrupt test passed 12 of 12, the lock_rank and muse_followup tests 17 of 17 each, the new unit test 12 of 12 (the `subagents::` filter leaves the interrupt test and the unit test out); clippy is clean. The earlier draft 34adbc63e passed the same set. On the base fc5e3f13b, the lock_rank test failed in 13 of 13 full runs of the `#2604` baseline.
- Evidence only, never an assertion: with its own pane, the muse_followup drain took 7.3 s in 3 of 3 rounds (load1 178 to 187); on the shared `owned` pane, 68.0, 55.4 and 42.5 s (load1 166 to 178).
- Negatives: the fake's slow tool ending by itself at once makes the interrupt test fail ("timed out waiting for interrupted"); with the send deadline removed (readiness timeout 30 s) the lock_rank test fails; with the old wording, the unit test fails in under 1 s. Without `use_pane`, both pane tests still pass, because their behaviour asserts hold and the muse_followup drain's 75 s retry rescues it. So `use_pane` is kept as isolation by design, and its effect shows in time only.
- Left open: the muse_followup test still runs on the system clock against `drain_pending`'s product deadlines; `#2596` tracks the injectable clock. Found along the way and filed: `#2593`, `#2594`, `#2595`, `#2604`, with notes on `#2487` and `#2563`.
