---
title: 'screenshots-label-longpress-detached: the phone screenshot walk sometimes fails walking into state 153-label-longpress-sheet with "Element is not attached to the DOM"'
status: open
priority: 2
assignee: cl-flaketriage
issue_type: bug
labels:
- vibe-talk
- screenshots
- flake-triage
- hot-host
created_at: 2026-11-28T21:47:00-05:00
updated_at: 2026-12-01T07:50:00-05:00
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
