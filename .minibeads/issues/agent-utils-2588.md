---
title: 'agent-teams-health-parallel-flakes: health tests fail intermittently in a full parallel library run'
status: closed
priority: 2
issue_type: bug
labels:
- agent-teams
- tests
- flake-triage
created_at: 2026-11-30T00:30:00-05:00
updated_at: 2026-11-30T00:30:00-05:00
---

# Description

In a full parallel library test run of the team-messaging crate (default thread count), one of the coordinator-health tests intermittently fails, a different one each time. Observed failures include the pinned-designation, pinned-agent, unreachable-orchestrator, healthy-root, and cloud-info tests. The same tests pass:

- every time in isolation (one test at a time),
- every time as the health subset alone (17 of 17, repeatedly),
- in a full library run at a reduced thread count (4 threads),
- inside the portable validation gate on the same commits.

The governing rule is that a test that fails under parallelism gets fixed, not tolerated: no gating verdict may depend on host scheduling.

Candidate shared resources the tests contend on, to be confirmed by whoever picks this up: the health checks read live process and coordinator-index state for the whole test process (one test binary hosts every test, so one test's fixture is visible to another's scan); at least one unrelated test in the same binary changes process-wide state (a umask change); and several fixtures reason about the test process's own ancestry and liveness, which parallel tests mutate by spawning children.

# Design

- Find which shared resource each flaky health test actually reads: a live-process scan, a coordinator index directory, process-global mode state, or its own process ancestry.
- Isolate it per test (a private index directory and fixture processes whose identities cannot collide), or wait on the condition the test means to assert with a generous hang backstop.
- No verdict may come from a fixed wall-clock budget, and no test may be disabled without naming this issue and the condition-based replacement.

# Acceptance Criteria

- The full library suite passes repeatedly (at least 10 consecutive runs) at the default thread count, with run count recorded in Notes.
- Each previously flaky test passes both in the full run and in isolation.
- The fix names the shared resource that was contended on, in Notes.

# Notes

Observed 2026-11-29 and 2026-11-30 during unrelated team-messaging work: full-suite runs intermittently lost one health test while the focused health subset stayed green, and the portable gate stayed green on the same commits. Filed as its own issue so the flake is fixed rather than carried as a known red.

Same signature seen 2026-12-01 in the sibling coordinator crate's library suite: one chat-runtime bridge test failed in a full parallel library run (3,173 passed, 1 failed) and passed in isolation repeatedly, including at reduced thread counts. Whether it shares this issue's root cause is unproven; it is recorded here because the pass-isolated / fail-in-full-run shape matches, and whoever confirms the shared resource should check both suites.

[spacecraft-preview] Closed. Shared resources, proven in this order:

- Process-wide `AGENT_TEAMS_AGENTCTL`: the fake-agentctl proof test set it
  to a script answering `coordinator` for every registry, and parallel
  health tests resolve fixtures through `coordinator_show`, so a fixture
  designated `coord` read as missing `coordinator`. The binary is now
  injected, as is the cloud fake (`AGENT_TEAMS_AGENTCLOUDCTL` had the
  same unsound set_var shape); no library test sets either variable.
  Exception, outside this library suite: the separate `model_harness`
  integration binary still sets `AGENT_TEAMS_AGENTCTL` under its
  `FAKE_BIN_ENV_LOCK` (which serialises the writers, not every reader).
- Fork-inherited descriptors: a just-written fake could exec as ETXTBSY
  (`coordinator show` and the bounded cloud probe now retry only that
  spawn error), and an assembly flock closed without unlocking could stay
  held by a sibling thread's forked child, so the same sweep skipped its
  own parking step (the lock guard now unlocks explicitly).

Evidence on the final tree: 10 consecutive full library runs at the
default thread count, 134 passed each; health subset 17 passed; the named
fake, cloud-probe, and orphan-parking tests passed together; clippy clean.
Sibling check: the coordinator crate does not read
`AGENT_TEAMS_AGENTCTL`, so the first cause is not shared; its chat flake
remains unproven and is not claimed fixed here.
