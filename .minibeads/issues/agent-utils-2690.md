---
title: 'headless-repin-test-single-shot-liveness: judge the post-crash repin from event order, not a single liveness read'
status: open
priority: 2
issue_type: bug
assignee: mu-bootrecovery2
created_at: 2026-12-01T12:04:00-05:00
updated_at: 2026-12-03T21:04:00-05:00
---

# Description

[watermelon-full-preview] `an_execing_launcher_repins_after_an_unexpected_harness_exit` (headless wrapper tests) reads process liveness once, right after its repin wait. The second harness generation is a crash fake: recovery returns the doomed input to its lane, the wrapper redelivers it, and that generation exits on it on its own schedule, while repinning rides the wrapper's pin-retry cadence. Whether the single liveness read lands before or after that exit is relative scheduling, so under gate load the test reads Dead for a correctly repinned identity (gate red on the landing-1b tree, 2026-12-01; equal zero failure rates locally on the 1b tree and on landed main, solo and module-parallel). The product behavior is not in question; the assertion shape is (rule 346: no wall-clock-shaped verdicts).

# Design

Judge from event order instead of a single-shot read: the pin for the second generation must be recorded (hooks record and harness file, already waited on as conditions) before that generation's exit is observed, and the pinned identity must equal a fresh observation taken while the generation is provably up — or wait on the liveness condition itself with the fixture's condition wait (bounded, reported as a timeout with events, not as a wrong-verdict assert). Keep every existing assertion about which identity is pinned (post-exec, not the launcher, not the stale one); only the liveness judgment changes shape.

# Acceptance Criteria

- Fixed AND un-ignored AND 20/20 on a hot host. Until then the test is quarantined with `#[ignore]` (liaison 1454, rule 346): it still compiles and still runs on demand with `--ignored`, but a gate never waits on its load race.
- The test no longer contains a single-shot liveness assert after a condition wait; the repin verdict follows from recorded event/hook order or a condition wait on liveness itself.
- The test still fails if repinning never happens (mutate by pinning the stale identity: red), and still proves the launcher stayed in the spawn path.
- Repeated local runs under module parallelism stay green at the same rate as the surrounding wrapper suite.

# Notes

Sequenced after #2662 agentctl-revive-old-generation-pane-not-found. The gate red that filed this was waived for landing 1b of #2668 headless-wrapper-quarantines-inputs-on-crash-restart after paired rate probes on both trees came back equal-zero.

Restaffed 2026-12-03 with mu-bootrecovery2 (was mu-bootrecovery).
