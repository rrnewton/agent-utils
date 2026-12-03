---
title: 'screenshots-label-longpress-detached: the phone screenshot walk sometimes fails walking into state 153-label-longpress-sheet with "Element is not attached to the DOM"'
status: closed
priority: 2
assignee: cl-flaketriage
issue_type: bug
labels:
- vibe-talk
- screenshots
- flake-triage
- hot-host
created_at: 2026-11-28T21:47:00-05:00
updated_at: 2026-12-03T08:29:00-05:00
closed_at: 2026-12-03T08:29:00-05:00
---

# Description

`vibe-talk.shots.screenshots-phones` failed in the nightly main-tip gate on main 0dbaf822 (gate run 1795917684887229014-fc661bfe, 2026-11-28; the run exited 31). One state's walk did not complete. The exact failure text:

    screenshots.py: state '153-label-longpress-sheet' was NOT reached: the walk into it did not complete (Error). Nothing was captured for '153-label-longpress-sheet' — an approximate picture under that name would be a false record of what the page does. (Locator.scroll_into_view_if_needed: Element is not attached to the DOM)

- **Profile:** `android-412`, the only profile that has this state. In the same profile the label states before it were captured (`150-label-picker-menu`, `151-label-picker-keyboard`, `152-label-added`).
- **Where:** `_act_label_longpress_sheet` in `vibe-talk/scripts/screenshots.py`. After `_glossary_channel(driver)` it calls `driver.page.locator(LABEL_ROW).scroll_into_view_if_needed()`. The row's node was replaced by a re-render during that call, and Playwright raised `Error`, not `TimeoutError`.
- **Also in the log:** at the start of the `iphone15` profile, before its first state, the step printed:

      Task was destroyed but it is pending!
      Future exception was never retrieved
      future: <Future finished exception=TargetClosedError('Target page, context or browser has been closed')>
      playwright._impl._errors.TargetClosedError: Target page, context or browser has been closed

  #2175's triage found that these `TargetClosedError ... Future exception` lines also appear in passing walks. The failure signature here is the scene-153 line.
- **Family:** a new signature in the #2175 browser-load family (screenshot walks under host contention). It is distinct from scene 82 (#2535, `state '82-agent-replies-jump' was NOT reached ... (TimeoutError)`): a different state, the `Error` class rather than `TimeoutError`, and a detached element rather than an expired wait. So the #2535 known-red signature does not cover it.

**Signature, if it becomes a known-red entry:** `state '153-label-longpress-sheet' was NOT reached: the walk into it did not complete \(Error\)`. A known-red entry needs a main control first (liaison 1229).

# Design

- Make the walk condition-based (owner rule 346). Before it scrolls or dispatches pointer events, wait until the glossary channel has finished rendering: the label row is attached, and the message list is still (the same pattern as #2531's still-list wait). Then locate the row again and act on it. If the element detaches between the locate and the scroll, re-locate and retry, with a generous hang backstop and no fixed sleep.
- The two `wait_for_function(..., timeout=10_000)` waits for the details sheet are already condition waits. Check whether 10 s is a hang backstop or acts as a budget under load, and raise it to a generous backstop if a loaded run comes near it.
- Fix the shared walk prefix, since `154-label-longpress-picker` reuses `_act_label_longpress_sheet`.

# Acceptance Criteria

- The `android-412` walk reaches `153-label-longpress-sheet` and `154-label-longpress-picker` 10 times in a row at host load1 >= 237 (75% of 316 hardware threads), with load1 recorded for each run.
- No fixed sleep or fixed wall budget is added to the walk.

# Notes

Filed by `cl-rule346` at the lead coordinator's request (2026-11-28; number pre-assigned), from the nightly main-tip gate on 0dbaf822. Issue only, no code. Related: #2175 (browser-load family), #2535 (scene 82, a different signature), #2531 (the still-list wait pattern), #2279 (the label long-press feature these states show).

2026-12-01 (cl-flaketriage): taken under #2655. Kept reds fail about 2 s after the previous capture with "Element is not attached to the DOM" (a race, not a timeout). One was on a main-tip gate (0dbaf8220, state 153). From reading the code (inference): the scene calls scroll_into_view_if_needed once on the last row, with no retry, and a re-render right after load detaches it. Next: the instrumented focused walks, then a locator that re-resolves and retries.

2026-12-01 (cl-flaketriage): cause found and fixed. A fresh page draws the row 152 labelled twice: from the first timeline read, then again when the labels list that read's moved `labels_revision` asks for (`GET .../message-labels`, `app/postfactolabels.ts` noteRead and applyList) lands. The scenes settled on "rows and no loading line", which holds while that read is out, so the scroll and press could hold a node the page then replaced. Evidence: with a Playwright route holding the labels read (no timer), the old settle passed with it out and releasing it replaced the row, in 3 of 3 runs; with the fix the settle did not resolve while the read was held and resolved only after the row was replaced, then 153 and 154 were captured, 3 of 3. The fix: a shared settle in `vibe-talk/tests/browser_waits.py` (channel reads counted until their body arrives, settled at two task boundaries, the hang backstop the only clock), and a press that finds, scrolls and presses the row in one evaluation and presses again only when the pressed row left the page. Focused walks with the fix: three walks at once 30 of 30 (load1 136 to 150), the phone walk alone 10 of 10 (load1 126 to 138); none of these runs reached the load1 >= 237 bar of the acceptance criteria.

## Resolution

[claude-opus-5-5, cl-flaketriage] 2026-12-03: fixed by e58c62f85 (2026-12-01), "the label long-press scenes wait for the channel's reads, then press the row in one evaluation".

The cause: a fresh page draws row 152 twice, the second time when the labels read lands, so the scene's scroll and press could hold a replaced node. The old settle was reproduced passing deterministically with the labels read held by a route, and releasing the read replaced the row (Notes, 2026-12-01).

Every red of states 153 and 154 was on a head without e58c62f85: the 11-28 main control 0dbaf8220, and 3c75921df, f29144f13, 311a1f050 and 5bb486b8a (twice).

Confirmation, in place of the Acceptance Criteria's hot run (the review accepted this on 2026-12-03): all 16 retained `vibe-talk.shots.screenshots-phones` runs on heads that contain e58c62f85, taken from the gates' kept step logs. load1 was not recorded for any of them: the gate journals carry no load1, and the host's load1 log stops at 11-28.

| step finished (ET) | head | phones step | 153 and 154 | load1 |
|---|---|---|---|---|
| 12-01 9:54 PM | b46ff6d06 | red | not reached (the run stopped at state 30) | not recorded |
| 12-02 12:23 AM | 391ea6f35 | pass | ok, ok | not recorded |
| 12-02 7:17 AM | 74a9b95c2 | pass | ok, ok | not recorded |
| 12-02 8:20 AM | 9cd5cf62f | pass | ok, ok | not recorded |
| 12-02 1:31 PM | 1a5a9788a | pass | ok, ok | not recorded |
| 12-02 4:34 PM | 279689fd0 | pass | ok, ok | not recorded |
| 12-02 4:45 PM | 8ba444ffd | pass | ok, ok | not recorded |
| 12-02 6:15 PM | 8ba444ffd | pass | ok, ok | not recorded |
| 12-02 10:38 PM | a521ee229 | pass | ok, ok | not recorded |
| 12-03 12:17 AM | d8566b8a8 | pass | ok, ok | not recorded |
| 12-03 2:28 AM | 88c1df035 | pass | ok, ok | not recorded |
| 12-03 3:50 AM | e8ca72e8e | pass | ok, ok | not recorded |
| 12-03 4:54 AM | 4ae4b66c6 | pass | ok, ok | not recorded |
| 12-03 5:03 AM | ad355c867 | pass | ok, ok | not recorded |
| 12-03 5:43 AM | ab31375c8 | pass | ok, ok | not recorded |
| 12-03 6:58 AM | 4cb42529f | pass | ok, ok | not recorded |

So 15 runs reached both states and passed, with no recurrence. The one red is a different form, on watch in the #2655 class (screenshot walk timeouts under concurrent gates): `state '30-channel-picker-in-bar' was NOT reached ... (TimeoutError)`, after `Page.wait_for_function: Timeout 30000ms exceeded`. No known-red entry was made for this issue.
