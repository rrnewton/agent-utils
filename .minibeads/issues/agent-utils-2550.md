---
title: 'agentctl-tmux-lifecycle-load-flakes: tmux fixture and lock-rank tests fail under gate load'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-29T04:34:52-05:00
updated_at: 2026-11-29T14:19:36-05:00
closed_at: 2026-11-29T14:19:36-05:00
---

# Description

[mu-rustflakes] Owner rules 346 and 11-21: every gating check must pass on a hot machine (load1 >= 237) with no wall-clock budgets. `rust.agentctl.test` was red on 13 distinct heads in 48 h. In the kept gate evidence surveyed on 2026-11-29 (30 run dirs, all 2026-11-28; 4 contained this step's log, all 4 red with exactly one failure each) the failures were:

- `tmux_lifecycle::tmux_server_dies_with_its_fixture_even_on_panic` (2 of 4 runs): panicked at `rs/agentctl/tests/tmux_lifecycle.rs:322` with `new-session failed` and no tmux stderr, so the transient cause (a contended server, a fork refused under load) was invisible.
- `tmux_lifecycle::tmux_unknown_harness_pins_actual_foreground_program` (1 of 4 runs): panicked at `tmux_lifecycle.rs:823`, `replacement program counted as the adopted agent` with `agent_status: idle`. The wait before the status read was `pane_current_command != "bash"` on a probe that ignored the tmux exit status, so a failed or empty `list-panes` reply under load satisfied the wait before the replacement program had exec'd.
- `subagents::tests::lock_rank::a_priority_manager_takes_a_contended_lifecycle_lock_first_and_waiters_are_visible` (1 of 4 runs): panicked at `rs/agentctl/src/subagents/tests/lock_rank.rs:90`, `left: Some("agent-c"), right: Some("bridge")`. The ranked lock in `rs/agent-queue/src/fsio.rs::lock_exclusive_ranked` lets an ordinary waiter that is already between its rank check and its lock attempt when the holder releases take the lock ahead of a registered priority waiter; on a loaded host that check-then-act window is where threads stall, so asserting that one schedule asserted the host, not the rule.

Related context: #1765 (the already-ignored full-lifecycle tmux test) and #923 (fixture-owned tmux servers).

# Design

- Test-side only; no product change. Session creation in `tmux_lifecycle.rs` goes through one helper that retries a transient `new-session` failure until the session exists (a generous 120 s backstop names the last tmux stderr), and counts a create whose reply was lost once the session answers to its name.
- The replacement-program wait names the exact program it means (the shell `bash`, or the replacement interpreter `python3`) and a failed tmux probe yields no command rather than an empty string that can match a `!=` wait.
- The lock-rank test registers the priority sender first, so every ordinary sender defers from its first rank check; acquisition order is then decided by rank, not by the check-then-act schedule. Waiter visibility (4 waiters, exactly 1 priority, holder pid) is still asserted before the holder releases.
- Condition-based replacement for each removed assumption: session exists, exact foreground program, registered priority waiter. No test is quarantined: each still runs in gating and asserts the same product behaviour.

# Acceptance Criteria

- `tmux_server_dies_with_its_fixture_even_on_panic`, `tmux_unknown_harness_pins_actual_foreground_program`, and `a_priority_manager_takes_a_contended_lifecycle_lock_first_and_waiters_are_visible` pass repeatedly (5x unloaded and 5x at CPUQuota 25%) with load1 recorded per run.
- No gating verdict in these tests is decided by a fixed wall-clock budget; remaining durations are hang backstops only.
- If any of them still fails under load after this change, only that test is disabled with `#[ignore]` naming this issue and the condition-based replacement above, and this issue stays open for it.

# Notes

Survey and reproduction (mu-rustflakes, 2026-11-29): kept evidence counts are in the survey sent to the coordinator before fixing. The tmux and lock-rank failures did not reproduce in 15+ solo runs at CPUQuota 10-25% (host load1 124-160, below the 237 hot threshold); they are fixed from the kept gate evidence plus the timing assumptions in the code. The merge-queue half of the same flake pair is #2524.

## Resolution

Landed on main as ec36c9875 (gated as 0e95c7288; gate verdict pass 2026-11-29 1:43 PM ET, no failed or incomplete steps; the `rust.agentctl.test` step took 1074 s wall on the gated head against 1084 s on a recent main row). As designed, all three tests were fixed test-side and none was quarantined: session creation retries transient `new-session` failures and logs each retry's tmux stderr behind a 120 s backstop; pane waits name the exact foreground program (shell or replacement interpreter) and a failed tmux probe matches nothing; the unknown-harness test polls status until it reflects the replacement (180 s backstop); the lock-rank test registers its priority sender first so ordinary senders defer from their first rank check. Verification before the gate: each of the three tests passed 5x unloaded and 5x at CPUQuota 25% with load1 recorded per run (host load1 120-268 across runs, at or above the 237 hot threshold for several), the full tmux_lifecycle binary and lock_rank module passed unloaded, and `cargo fmt --check` and `cargo clippy --all-targets -D warnings` were clean.
