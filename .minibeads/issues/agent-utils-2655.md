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
updated_at: 2026-12-05T02:25:00-05:00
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

2026-12-03 (cl-flaketriage): scene 82 again, from the nightly main tip d5c4d0ce0, which went red only at `82-agent-replies-jump` (laptop-1280). A second full gate failed the same scene within a minute.
- The kept failure report shows the page idle at the 45 s timeout: the jump chip still shown, nothing selected, no channel read out, not loading, the list at its foot, and two timeline reads made.
- The same tree passed 5 of 5 solo runs (load1 120 to 122). The page and walk code were unchanged since the last passing run of the scene, except the screenshot runner's server start. Host load1 was 248 to 289 when the gates failed. Not a page regression.
- Withdrawn: an earlier inference that a timeline read landing just after the press redraws the list and drops the selection.
  - Solo, and even at a 10% CPU quota, the page makes only one timeline read (`view=flat`, `reason=enter`) before the press.
  - With Playwright's page clock fast-forwarded 46 s right after the press, the page's own 45 s poll (`view=main`, `reason=poll`) lands just after it. That reproduces the red run's exact reads, and the old act stayed green.
  - So the second read in the red log was most likely that poll, made during the 45 s wait: a consequence, not the cause.
- Remaining explanation, a code inference with no run behind it yet: the press was a no-op.
  - `jumpToUnread` re-measures where the newest unread is, and the owner's root counts as unread for that only once `data-unread-replies` is drawn on it (`rowIsRead`; drawn by `drawThreadChips` from the store's thread state).
  - The chip's answer is held between render passes (`unreadAboveTarget`, keyed on the rows' read state, `unreadKey`). A chip that disagrees with a fresh measure therefore needs a missed render pass or a layout change. A press made then finds no target, and the old act never pressed again.
- The act was revised; see its commit. The owner presses once, so the walk does too (liaison 1665).
  - It presses when the root carries the mark, the chip is up and the reads have landed. The ready check, the click and what the click did are one evaluate, read synchronously after the click. A check that fails inside it makes no click.
  - If the root is not selected, it names what the press did, judged by the root, the chip and the selection, never by an unrelated redraw: `jump press ignored while ready (press 1 of 1)`, with the chip hidden and nothing selected, the selection gone to another row, or no change at all. Each names any row selected before the press, and comes with the page's state. A root already selected before the press is its own red.
  - The only retry: Playwright reports the press itself was not delivered, never after the page went away, and only after the ready waits again. Every run prints its press and retry counts.
  - Every wait is a condition, with no fixed sleep after the press.
  - (A first revision pressed again after any state change. The cold review found that could hide a press the page ignored while ready, so it was replaced.)
- Evidence, 2026-12-03. Every round was state 82 alone (laptop-1280, dark), each in its own user scope through the disk-floor wrapper, load1 115 to 155.
  - The old act was never made red under any stand-in. A fixed 3 s hold on a second timeline read: 5 of 5 green. A hold released just after the press: 7 of 7. A same-view change at the press: 1 of 1. The clock stand-in: 1 of 1. Record-only runs, solo and at a 10% CPU quota: 4 of 4.
  - The bounded attempt held the root's `data-unread-replies` off for 2 s after the page first drew it, then restored it. The old act passed 5 of 5, and 5 of 5 at a 10% quota: the chip stayed hidden until the mark returned, so the old act's single press came after it. (A first set of 10 rounds was void: the stand-in's own script threw at page start.)
  - The single-press act, with its press read in one evaluate, passed 5 of 5 under the clock stand-in, where the page's 45 s poll lands right after the press, and 5 of 5 at a 10% CPU quota (load1 120 to 175). Every round printed `presses 1, delivery retries 0, not ready at the press 0`.
- So the nightly red is not reproduced, and its cause is not shown. The revised act is a robustness change: one press on the page's own condition, and a press the page ignores while ready is now a named red with its state, not hidden. It is not a shown fix of that red (liaison 1659). The rule of three solo passes for page heads stays until a real cause is shown.

2026-12-05 (cl-flaketriage): one more screenshots-walk timeout on a lane head: head b46ff6d06, gate run 1796170838654611303-c937fb25 (2026-12-02), step `vibe-talk.shots.screenshots-phones`, state 30-channel-picker-in-bar: `Page.wait_for_function` timed out at 30000 ms waiting for `#discord-log > li` to grow past the walk's start. The head touched no vibe-talk file. It is the only untouched red of this step since #2540's fix (e58c62f85) in the 7 days to 2026-12-05, per cl-flaketriage's frequent-reds triage. The same gate was also red on `rust.agent-teams.test` and `vibe-talk.check.ios-keyboard-send-browser`. The ledger row has no load figures. Whether other gates ran at the same time is not recorded. It is listed here as a sighting, and the fix belongs to #2223 (the walk's fixed waits).
