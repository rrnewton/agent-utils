---
title: 'search-clear-fold-moves-reader: a search clear with the reader on a far card moved the folded message 66 px on main 0dbaf822, with page writes (hot host, 412x915 by touch)'
status: closed
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
- hot-host
created_at: 2026-11-28T22:26:00-05:00
updated_at: 2026-11-29T17:02:00-05:00
closed_at: 2026-11-29T17:02:00-05:00
---

# Description

The R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`, `#2426`) failed its clear-fold check on main 0dbaf822's page, 2026-11-28 at 10:17 PM ET. It ran at 412x915 by touch, under CPUQuota 50%, at load1 463:

"phone-412: the reader's message 640 moved 66.00 px through the clear (from 357.8 to 423.8; writers ['165->10818 writeHold < restoreScroll < preservingScroll < ... < renderServerSearch', '10818->5423 eval < UtilityScript.evaluate < UtilityScript.<anonymous>', '3520->3314 writeHold < restoreScroll < preservingScroll < holdingReader < Object.holdingReader', '3314->0 Object.holdRowAt < Object.holdRowAt < placeFilterAnchor < ... < inColumn'])"

- The check: the reader stands on a far search card and clears the search, with every read held on the wire. The clear folds that card whole into the store as an island of one (R4, no read). The folded message must stand where its card stood (rule 370: at most 0.5 px). Here it moved 66 px.
- Unlike `#2538`, the list was moved by the page's own writes. The last four `scrollTop` writes listed are the scroll keeper's holds: `holdingReader`'s restore, then `placeFilterAnchor`'s `holdRowAt` to 0. The list shows the last four writes since the walk began recording, so some of them may come from before the clear.
- It was caught by the instrumented copy of the walk used for `#2538`, one of 14 runs on main's page at load1 229-463. The same check passed in round 1 of `#2538`'s A/B (no quota, load1 143-233), 10 of 10 on the 39df6cec page and 10 of 10 on 0dbaf822's.
- A real reader could meet this: a clear that moves what they were reading, through the page's own holds, on a busy device.

# Design

- First reproduce it, with the walk's write log widened to every write since the clear (not the last four) and the stack of each. Use the hot or quota form, alternating main's page with the deployed 39df6cec page, to see whether it predates `#2490` and `#2527`.
- Then name which hold moved the folded row and why: the reader's hold, placed against a card that the fold replaces, or the filter anchor's placement after the clear.
- The fix is in the page; the walk keeps the check as it is.

# Acceptance Criteria

- The clear-fold check passes N of N under the hot or quota form, where it fails today, with load1 recorded.
- A walk check, or a unit test of the hold, that fails on the culprit tree and passes after.
- A clear with the reader on a far card keeps the folded message within 0.5 px.

# Notes

Filed by cl-loading at coordb's request, 2026-11-28 ~10:30 PM ET; the number is coordb's. Kept apart from `#2538`, whose failure is a walk artifact (Playwright's scroll into view, with no page write).

## Resolution

A walk artifact, not a page bug; there is no page change. The old walk measured the reader's place while its own touch swipe was still flinging the list, and the page held the reader where they stood when it handled the clear. The liaison accepted this under the flake rule (1297): a named cause, the main control 0 failures, an on-demand reproduction with the page's share at 0.00 px, and the original write log fits. Investigated by cl-loading, 2026-11-29, 2:00-5:00 PM ET.

- The probe: an instrumented copy of main a0cbe590's walk. It logs every write to the list's place from the clear on (scrollTop, scrollTo, scrollBy, scrollIntoView), each with its full stack, plus a per-frame trace of scrollTop and the list's height. It prints them whether the check passes or fails. Phone 412x915 by touch, the main page a0cbe590 and the 0dbaf822 page, load1 142-271.
- Today's walk never fails the check: 195 clears, 0 over 0.5 px, every one 0.00 px.
  - CPUQuota 50%, the clear scenes (clear, note, label, open-thread): 20 runs, 60 clears (30 on each page).
  - CPUQuota 25%, every phone scene, main: 8 runs, 24 clears. The 0dbaf822 page fails earlier there, at `#2507`'s top-edge growth check, which it predates.
  - CPUQuota 10%, the clear scenes: 16 runs, 48 clears.
  - The reader placed on far card 640, as in the original failure (scrollTop 3683 -> 3477 -> 0, against its 3520 -> 3314 -> 0): no quota, 12 clears; CPUQuota 10%, 48 clears. Plus a 3-clear smoke run.
  - Each clear writes twice: the reader's restore (writeHold < restoreScroll < preservingScroll < holdingReader, or renderServerSearch's holdingHeadChange), then placeFilterAnchor's holdRowAt to scrollTop 0 with head room. These are the two writers the original failure listed.
- The cause, reproduced on demand: the probe ends the reader's approach with a fast swipe lifted with no hold, and clears at once.
  - At CPUQuota 25% on both pages (12 runs, 16 clears), the walk measured moves of 39-288 px in 11 clears.
  - Each equals, to the pixel, the list's own travel between the walk's measure and the clear's first page write. The fling is falling scrollTop, so content moves down.
  - The page's share was 0.00 px in 11 of 11, and the list stands still once the holds are written.
  - Position and scrollTop are read in one evaluation; an earlier pass that read them apart left a false remainder of about 95 px in 2 clears.
- The original failure fits.
  - It came from the instrumented copy of the 0dbaf822 walk, whose to_middle had no wait for a still list. `#2545` added that wait (fe6113e2), and `#2538` added the one before seam taps.
  - Its write log has the walk's own write ("10818->5423") and then the clear's restore ("3520->3314") with no write between. The list travelled 1903 px by itself, a fling from the walk's 120 px swipe at load1 463, as in `#2538`. So the 66 px is the tail of that fling between the walk's measure and the clear.
- The logs, in cl-loading's scratch, r4c/:
  - p2544/probe_walk.py (the instrumented walk) and p2544/attribute.py (puts each measured move against the list's own travel);
  - p2544/runs-q50/, runs-all-q25/, runs-q10/, runs-card640-q400/, runs-card640-q10/ (the 195 clears);
  - p2544/runs-fling300-q25/ (the reproduction, 11 of 11 attributed), plus runs-fling300-q25-v2/ and runs-fling300-q400/ (the earlier passes);
  - probe2538/run-0dbaf822-w1-7.log (the original failure and its write log).
- Follow-up, as the liaison asked (1297): the walk's clear_on_card waits for a still list (stand_still: frames unchanged, a condition wait with no fixed sleep, rule 346) right before it measures, whatever the reach. That is its own commit in `#2502`'s landing, or shipped alone if folding it in would delay `#2502`.

Related: `#2426` (R4), `#2538`, `#2507`, `#2545`, `#2502`.
