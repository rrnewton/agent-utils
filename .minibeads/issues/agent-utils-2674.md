---
title: 'vibe-talk-documents-browser-popup-timeout: the documents walk waited 120 s for the new tab a Control-click on a document link should open'
status: open
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-04T18:44:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `vibe-talk.check.documents-browser` failed on a gate of f9ffbe2ed (main b6b41fd6d plus an agentctl-only change), so main produces this red:

`playwright._impl._errors.TimeoutError: Timeout 120000ms exceeded while waiting for event "page"`

It is raised at `vibe-talk/tests/documents_browser.py` line 940 (at f9ffbe2ed): the walk opens `guide.md`, waits for its heading, then Control-clicks the body link "the next document" inside `expect_page` and waits up to the hang backstop for the new tab. No new page arrived in 120 s: either the click did not reach the link (the page moved under it, or the link was not ready), or the page handled the Control-click in place instead of letting the browser open a tab.

#2624's Notes name a different documents failure, `#2656 vibe-talk-documents-read-browser-screenshots-channel-cell` (the documents-read browser screenshots); by its title it is another walk and another form, so this issue stays open on its own. #2656's file is not on main yet, so the comparison is by title only.

# Design

- Reproduce the walk on main, alone and beside a busy host, and record what the page did with the Control-click (the click target at that moment, any in-place navigation, the console).
- Fix the walk to wait on the link's ready condition before the click, or fix the page if it swallows the modified click.

# Acceptance Criteria

- The cause is named with evidence from a reproduction.
- The walk passes repeatedly on main with the host above 75% CPU (runs and load1 in Notes).

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb (liaison 1416); the number is from coordb. No commit between f9ffbe2ed and main 5b96ed514 touches `documents_browser.py`. Related: #2624, #2656, owner rule 346. No known-red entry (#2536).

2026-12-01 (cl-flaketriage): not reproduced (6 of 6 local runs green, 11 to 14 s, load1 140 to 172), and this is still the only kept sighting of the form. A probe found a walk race: after opening guide.md the walk waited for "#doc-body h1", which the PREVIOUS document's heading ("Demo deployment report", read before the walk went back to the list) already met; in 3 of 3 probed runs the guide's link was not there yet at that moment, and the Control-click relied on Playwright's auto-wait while the reader swapped documents. Coordinator's decision: fix that race and instrument the popup wait, without claiming the fix explains the timeout: a walk race fixed; the timeout is a single sighting, now instrumented. The walk now waits for guide.md's own heading and for the link that carries its GitHub address (condition waits under the hang backstop), a control at the start of the walk shows that wait refuses the previous document's heading, and a popup that never comes fails naming the reader's heading, the link's href and what the click hit. The issue stays open for the next sighting.

2026-12-04, a second sighting of this form: the gate of #2759's change (gate 1796376874783131336-87cc009b) failed `vibe-talk.check.documents-browser` with "the ctrl+click on the guide's link opened no page by the hang backstop". Solo reruns through `gate.py --rerun -- common/bin/dagrun run --dag validation.dag.yaml --keep-going --selected vibe-talk.check.documents-browser` were green on the change's tree 25801545d (208 s) and on main 50c0fc2c2 (195 s). The change doesn't touch `documents_browser.py` or the page. Cause unknown.

Priority raised to P1 the same day (the liaison, 2026-12-04; owner rule 346: gating checks must hold on a hot host). Next step: a CPU-quota repro of the documents walk, in a `systemd-run --user --scope` with CPUQuota (the team's recipe). If the form recurs a third time before a fix, the plan is to disable only that one walk step, not the whole documents-browser check. #2674 would be named in the skip, and this issue would say how to re-enable it. The liaison sees that plan first.

2026-12-04, CPU-quota repro (cl-flaketriage). The walk ran on main 93471c01c after a cold release build, each run alone in its own user scope. All 7 runs were green, every one passing the Control-click step that went red:
- no quota: 16 s at load1 204.9;
- CPUQuota=100%: 16, 17 and 16 s at load1 220.5, 208.1 and 197.9;
- CPUQuota=50%: 32, 33 and 34 s at load1 197.9, 194.4 and 200.5.

A CPU quota alone does not reproduce it, even at half a CPU, where the walk runs twice as slow. Both reds came inside a full gate, where this walk shares the host with the gate's other browser steps. The working hypothesis is concurrency with those steps, not CPU starvation. No concurrency repro is planned for now (the liaison, 2026-12-04).

Sighting count, stated exactly: 1 clean sighting plus 1 possibly caused by #2759.
- The clean one is the gate of f9ffbe2ed (Description).
- The second was on 7be920755, gate 1796376874783131336-87cc009b. That was #2759's first gate, whose custody runner is still under investigation, and its cold review could not exclude documents-browser (Chromium's helpers get a new parent under that runner).
- The third-sighting rule counts only heads without #2759's runner.

Next, test only: the fixed 10 s wall-clock wait after the popup opens (`documents_browser.py`, the `deadline = time.time() + 10` loop after the Control-click) becomes a wait on the condition itself (the popup's URL or the GitHub request seen), under a generous backstop that fails naming what it waited for. A mutation where the popup never navigates must give a clear failure.
