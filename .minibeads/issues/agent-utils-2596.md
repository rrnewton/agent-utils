---
title: 'subagents-test-target-lock-scope: every subagents library test shares one target lock for the fake pane owned, so unrelated tests queue behind each other'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T09:58:00-05:00
updated_at: 2026-11-30T13:16:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. In the `rs/agentctl` library tests:
- every `subagents` test `Fixture` launches its agent on the fake pane `owned` (`Fake::create_tab_with_pane`, `named_pane`);
- in `cfg(test)`, every test in the process shares one target-lock root (`agent.rs`, `test_target_lock_root`: "Within one process the tests still share one root, so concurrent senders keep exercising the real cross-queue flock").

So every send or drain in every `subagents` test takes the same host-wide target lock, the one for pane `owned`, and unrelated tests running in parallel queue on one flock. A test's own deadline then includes the time other tests hold that lock.

Measured during `#2575 agentctl-lib-tests-parallel-flake` (2026-11-30, release build of main, 316 test threads, TMPDIR in `/dev/shm` as the gate step sets it, host load1 160 to 230):
- `muse_followup::a_watchers_drain_types_a_queued_prompt_into_a_busy_muse`: its `drain_pending` took a median of 7.2 s (max 7.3 s, 52 runs) alone in its own process while the other 2,273 library tests ran. In the process that runs only the 882 `subagents::` tests it took 34 to 81 s (80.0, 78.6, 34.1, 81.2, 70.4 s). Its 30 s first drain ran out waiting for the lock every time, and only the 75 s retry kept it green.
- `lock_rank::a_send_whose_pane_never_becomes_ready_gives_up_at_its_deadline_and_releases_every_lock`: its 400 ms deadline ran out on that lock in 6 of 6 full runs, and in 3 of 3 runs of the `subagents::` tests alone. Alone in its own process under the same load it passed 2733 of 2733 runs.

`#2575` moves those two tests onto panes of their own (`Fixture::use_pane`). Every other `subagents` test still shares the lock, and any of them with a deadline, a lock bound or a readiness wait is exposed in the same way.

## drain_pending runs on the system clock; T3's outcome depends on the product deadlines

`#2575` (f2e390415) gave `muse_followup::a_watchers_drain_types_a_queued_prompt_into_a_busy_muse` (T3) a pane of its own, but the test still runs on host wall time. `ManagedAgents::drain_pending` (`subagents.rs`) gives the first drain a 30 s deadline (readiness and working waits of 10 s each). If a prompt is left, it retries it once with `drain_one` under a 75 s deadline (readiness wait 60 s); `MUSE_STEER_SETTLE` is 3 s. These are product deadlines, not test budgets, and T3 passes only if the drain finishes inside them on the system clock.

Measured on f065eba48 with only the `subagents::` tests, 3 rounds each (evidence only, never an assertion):
- with its own pane, the drain took 7.3 s each round, at load1 178 to 187;
- on the shared `owned` pane it took 68.0, 55.4 and 42.5 s, at load1 166 to 178. The 30 s first drain ran out each time, and the 75 s retry rescued it.

A hotter host, or a slower holder of a lock the drain needs, can still push T3 past both deadlines.

Fix: make the clock and runtime of `drain_pending` injectable, as `agent::drain_with_runtime` already takes an `AgentRuntime`. The test then drives time: the deadlines advance only when the test advances the clock, and the verdict waits on the prompt being typed, not on wall time.

# Design

- Scope target locks per fixture in tests, not per process. Tests that share one fixture, such as the `lock_rank` tests whose threads must contend, still share a lock. Unrelated fixtures stop sharing one.
- One way: a `cfg(test)` hook on `AgentApi` (for example `fn test_target_lock_root(&self) -> Option<PathBuf>`, default `None`). The subagents `Fake` returns a directory under its fixture root, `WorkspaceClient` forwards it, and `lock_resolved_target_with_runtime` locks under that root when it is set. The client-less callers (`agent::lock_target` and `lock_target_within` from `subagents.rs`, `stale_composer.rs` and the `identity.rs` test) need the same scope, or must be shown to stay outside fixture tests.
- Production lock roots and behaviour do not change. The `agent.rs` tests that exercise the real cross-queue flock on the process root keep doing so.
- Once every fixture has its own scope, `Fixture::use_pane` in the two `#2575` tests can stay, or go as redundant.

# Acceptance Criteria

- Two `subagents` fixtures running in parallel never contend on a target lock unless one test makes them share it on purpose. A unit test shows it: one fixture's held lock does not delay another fixture's send.
- In the process that runs only the `subagents::` tests, `a_watchers_drain_types_a_queued_prompt_into_a_busy_muse` without `use_pane` drains in about the time it takes alone (record the times).
- The full library passes 5x unloaded and 5x under a CPU quota at the default thread count, with load1 recorded per run.
- The `lock_rank` contention tests still contend as designed.
- T3 drives `drain_pending`'s deadlines with a test clock: no verdict in it waits on host wall time.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the `#2575` evidence; the number is from coordb. Related: `#2575`, `#1480` (the injectable target-lock root), `#1723` (a thread's own lock never contends), owner rule 346.
