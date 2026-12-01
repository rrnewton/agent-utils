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
updated_at: 2026-12-01T10:14:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `vibe-talk.shots.screenshots-desks` and `vibe-talk.shots.screenshots-phones` failed 35 and 22 times in the 7 days to 2026-12-01, nearly all on unrelated lane trees, each as a state that "was NOT reached: the walk into it did not complete". One red was on a main-tip gate: the nightly main tip 0dbaf8220 failed screenshots-phones at state 153 (2026-11-28 9:21 PM ET).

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

2026-12-01 (cl-flaketriage): a read-only pass over the 13 reds whose step logs survive (of 53 in the 7 days) found scene races rather than a slow walk:
- 6 at scene 82-agent-replies-jump (laptop-1280), a 45 s wait_for_function timeout (the harness multiplies a 15 s wait by 3);
- 4 at scenes 153/154-label-longpress (android-412), "Element is not attached to the DOM" about 2 s after the previous capture;
- 3 one-off expectation checks (106, 52, 41).
None is a Page.screenshot timeout, and the TargetClosedError lines appear in green logs too. The red walks ran at the normal pace up to the failing scene. Trees that touch the page, server or harness fail at the same rate as others. Overlap with other gates roughly doubles the odds, without significance (desks p 0.17, phones p 0.08) and with no dose-response. Other gates' browser walks are not the cause: the six main controls ran beside them and passed. Inference: the in-gate CPU box (the step's 4-CPU limit inside the gate's 48-CPU scope) matters more. The browser cap is per gate only.
From reading the code (inference): scene 82 scrolls once and waits for the jump chip, without the settle and re-scroll that scene 81 does; scenes 153/154 call scroll_into_view_if_needed once on the last row, with no retry; and walk_profile keeps only the first error line, so the failing wait is never named.
Plan: instrument the failing waits (name each one, record the page state, save a failure screenshot); run the focused scenes 20-30 times solo, under CPU quotas, and concurrently; fix the scene waits where a setup reproduces it.

2026-12-01 (cl-flaketriage): this issue is the umbrella for the concurrency and CPU-box question and for the harness instrumentation (91661067c: a failed scene names its last wait, records the page state, and saves a failure screenshot). The scene-wait fixes go under the scene issues, now assigned to cl-flaketriage: #2535 (82-agent-replies-jump timeout) and #2540 (153/154-label-longpress detached). The focused walks run after the instrumentation lands. A solo run is truly solo, and load1 is recorded per run; under CPU quotas when the host is busy.

2026-12-01 (cl-flaketriage): the instrumentation landed as 4de54989c (a failing walk prints its last wait, the page's state and a failure screenshot). This issue is the umbrella; the scene fixes go under #2535 (82-agent-replies-jump) and #2540 (153 and 154, the label long-press scenes). Focused walks on main 9a8346c98 (desk: laptop-1280, scenes 81 and 82; phone: android-412, scenes 150 to 154):
- one desk and one phone walk in turn under a CPU quota of 100%, 50% and 25%: 60 of 60 green (load1 at start 149 to 233);
- desk, desk and phone at once, unconfined: 29 of 30 green; the red was 154-label-longpress-picker, "Element is not attached to the DOM" after the rows-loaded wait (the #2540 race);
- the same three at once in one 100% CPU scope: 30 of 30 green.
So slowness alone does not produce it (quota runs up to four times slower all passed); the red needs concurrent walks. The solo walks come next.
