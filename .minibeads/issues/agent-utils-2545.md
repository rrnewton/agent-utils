---
title: 'scrollkeep-own-write-window: the scroll keeper counts a scroll event more than 1000 ms after its own write as reader input, a wall-clock rule deciding reader from page; attribute by the reader''s hand instead'
status: open
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- hot-host
created_at: 2026-11-28T22:30:00-05:00
updated_at: 2026-11-29T08:22:00-05:00
---

# Description

`vibe-talk/web/src/view/channel/scrollkeep.ts`'s scroll listener decides whether a scroll was the reader's by the wall clock. From b48ccfaa (2026-11-21):

`if (Date.now() - ownWriteAt > 1000) { userInputAt = Date.now(); clearFootRoom(); }`

- `ownWriteAt` is stamped by every write of the scroll keeper's own (`noteOwnWrite`).
- Any scroll event that arrives more than 1000 ms after the keeper's last write counts as the reader's input. It moves `userInputAt`, which every `userMovedSince(mark)` reads: the clear's fold of a far card, `compensatedDelta`, and filter placement (`filterplace.ts`). It also clears the room held past the foot (`#2076`).
- On a busy device the scroll event of the page's own write can arrive later than 1000 ms. The page then takes its own move for the reader's, and decides as if the reader had scrolled.
- That is page code deciding reader from page by elapsed time, which a hot host breaks: the owner's rule 346 (no wall-clock sensitivity), and the hot-machine rule of 2026-11-21.

It may explain part of the heat-only reds:
- `#2544`: a clear moved the folded message 66 px on main, at load1 463.
- The R4 walk's closed-moved red on `#2507`'s rebased head, 2026-11-28 at load1 334: "a clear after only the page moved the list folded something: 150 rows, not 49". A page-only move counted as the reader's makes the clear fold the card. That scene alone then passed 10 of 10 on both `#2507`'s page and main's, at load1 362-371.

# Design

Attribute by the reader's hand, not by time: the pattern `#2527` shipped in `createStartScrollWatch` (`vibe-talk/web/src/view/voice/followscroll.ts`).
- A scroll is the reader's only when the reader's hand came first: a wheel, a touch drag, a scroll key, or a pointer on the scrollbar.
- Any other scroll is the page's, however late its event arrives.
- The keeper already listens for `wheel` and `touchstart` on the list (they stamp `readerInputAt`). Add the scroll keys and a scrollbar pointer, as `#2527` does, and drop the 1000 ms test.
- A hand counts until its gesture's scroll has settled (a fling's momentum is still the reader's), not for a fixed time.

# Acceptance Criteria

- No wall-clock threshold decides reader from page in scrollkeep.ts.
- A unit test: a keeper write whose scroll event arrives "late" (any delay) does not move `userInputAt`.
- A unit test: a wheel, a touch drag or a scroll key followed by a scroll does move it.
- The R4 walk's closed-moved scene and `#2544`'s clear-fold check pass under CPUQuota 25% (or load1 at least 237), N of N, with load1 recorded.
- Every existing check of the reader's own scroll still passes (filter placement, `#1880b` compensation, `#2076` foot room).

# Notes

Filed by cl-loading at coordb's request, 2026-11-28 ~10:35 PM ET; the number is coordb's. cl-flaketriage implements it after `#2534`.

Related: `#2527` (`createStartScrollWatch`), `#2544`, `#2538`, `#2507`, `#2076`, `#1880`.

Accepted limits of the hand rule (the liaison's review 1251, nit n2). Two scrolls the browser makes for the reader, with no hand signal the page can hear, count as the page's:
- middle-click autoscroll (Linux and Windows desktops);
- the jump of the browser's find-in-page.
Neither is worth a listener. The page then treats the move as its own, as it treated any scroll inside 1000 ms of its own write before. A scroll key with focus on another control (Space on a focused button presses it) is not the reader's scroll either.

Accepted limit (the liaison's review 1266, issue note only): rendering frames stop in a hidden tab, so a hand with nothing else to end it (no scrollend, or no scroll) that opened just before the tab was hidden stays open until the tab is visible again and three frames pass. A scroll the page causes in those first frames back counts as the reader's. No code change.
