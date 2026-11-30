---
title: 'autoplay-follow-manual-scroll-walk: no browser walk checks that a manual scroll during autoplay is not fought'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
created_at: 2026-11-30T03:23:00-05:00
updated_at: 2026-11-30T03:23:00-05:00
---

# Description

Owner UI request 097 (`#1588 autoplay-follow-scroll`, filed as 1587 and renumbered) asked that, during autoplay read-aloud, the list follow the row being read. `#1588`'s design adds that "a reader dragging or flicking is never fought". The page's rule (`vibe-talk/web/src/view/voice/followscroll.ts`, `createFollowPause`) is: a scroll the follow did not cause pauses following until the highlight is back in the band or another read starts, and the follow's own scrolls never pause it.

That rule is covered only as pure state: `tests/js/view/voice.test.mjs` drives `createFollowPause` with `noteOwnScroll` and `noteScroll` calls. No browser walk scrolls the real list by hand while autoplay reads and then checks that the page leaves it there. The live wiring is untested in a real browser: `read-aloud.ts` must tell its own scrolls from the reader's, the pause must hold through the sentence and block-boundary follows within the same read, and the next read must resume following.

Until `#2585`, `tests/autoscroll_follow_browser.py`'s docstring claimed it checked this ("a manual scroll does not get fought"). It never did: the walk has no manual scroll. `#2585` removed the claim, and this issue tracks the missing check.

# Design

Extend `tests/autoscroll_follow_browser.py` or add a walk next to it with the same fake local-voice API, at 390x844 and desktop size. During an autoplay read, scroll `#scroll-area` the way a reader does, far enough that the reading row leaves the band: a wheel or touch drag through Playwright input, not `scrollTop`, so the page sees a scroll it did not cause. Then check:
- while the same read goes on, no follow scroll moves the list back: the reader's scroll position holds, read from a latch the walk injects at each `scrollend`, as `#2585` does;
- when autoplay moves on to the next message, the follow resumes and centres that row.

Every wait is a condition under the hang backstop (rule 346). "No follow happened" must be shown by a condition the page signals (the next read starting), never by waiting out a fixed time. A scratch negative in which the pause never engages must fail the walk.

# Acceptance Criteria

- A walk scrolls the reading row out of the band by hand during an autoplay read, and checks that the page leaves the list there until the read moves on, then follows again.
- It passes N of N at CPUQuota 25% (load1 recorded) on both viewports.
- A scratch negative with the pause disabled fails it, on each leg.
- The walk runs in a gate: a dag step, with `components.json` and the validation-graph contract checked.

# Notes

Filed by cl-flaketriage for coordb, 2026-11-30, after `#2585` (number from coordb).
