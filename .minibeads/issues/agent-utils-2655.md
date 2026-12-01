---
title: 'vibe-talk-shots-walk-timeout-under-concurrent-gates: the screenshots walks time out under concurrent gates but never on solo main runs, even hot'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T01:30:00-05:00
updated_at: 2026-12-01T01:30:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `vibe-talk.shots.screenshots-desks` and `vibe-talk.shots.screenshots-phones` failed 35 and 22 times in the 7 days to 2026-12-01, all on unrelated trees, in one form: a state "was NOT reached: the walk into it did not complete (TimeoutError)" (or TargetClosedError), or `Page.screenshot` timing out. None of those reds is on a main-tip gate.

Solo runs on main never reproduce it, even on a hot host:
- 2026-12-01 on 66867a771: desks 3/3 green (load1 278 to 237; two runs hot by the >= 237 bar), phones 3/3 green (load1 247 to 174);
- 2026-11-30 on c12763721: phones 3/3 green (load1 about 175).
So host load alone is not the cause. Inference: what differs in a gate is concurrency, other gates' browser walks and builds sharing the host at once, perhaps the same browser resources, ports, or the shots server's start-up under contention.

Until this is fixed, the coordinator waives this one form with one green solo rerun on a head that does not touch vibe-talk page, test or shots files (the liaison's standing rule). The known-red list no longer carries the shots entries (#2536).

# Design

- From kept gate logs (red evidence since about 2026-11-28), find what the failing walks were waiting for and how long, and what else ran on the host at that moment (the gate ledger and the other gates' journals).
- Reproduce with concurrency rather than load: two or three walks at once, or a walk beside a full gate's browser steps, and record which resource saturates.
- Fix the walk's waits so that they wait on the condition under the hang backstop, or isolate the shared resource; no wall-clock verdict.

# Acceptance Criteria

- The cause is named with evidence from a reproduction under concurrency.
- The walks pass repeatedly under the reproducing concurrency (runs and load1 in Notes), and alone.

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb; the number is from coordb. Main-control logs: cl-flaketriage's #2536 main-control runs. Related: #2175, #2536, #2077, owner rule 346. Taken up after #2639.
