---
title: 'search-bucket-walk-races-server-answer: the search bucket walk expects the loaded-only counts, but the page''s server search can answer mid-walk, adding older hits and shifting the list'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-28T19:17:00-05:00
updated_at: 2026-11-28T21:41:00-05:00
closed_at: 2026-11-28T21:41:00-05:00
---

# Description

`vibe-talk/tests/search_bucket_pinned_browser.py` searches "lantern" and checks three things:
- the bucket chips read "1 in main" and "3 in threads";
- after setting the list's `scrollTop` to 0, the first result starts below the chip panel ("the chip panel covers the first result");
- the chips stay pinned on scroll.

Those counts are exactly the LOADED hits: the lantern thread root 201, and its replies 204, 209 and 214. The fake server copy (`search_unmatched_browser.GapApi.search`) also holds three older lantern hits that are not loaded: 150 in main, 151 and 152 in threads. They reach the page only if its server search for "lantern" answers during the walk.
- On a fast run the walk reads the chips and moves on to "old lantern" before the page sends that request; the fake never sees a "lantern" search.
- On a slow run the request is sent and answered mid-walk. The chips then show the union, 2 in main and 5 in threads, which is the right count and stays so. The older rows inserted above also shift `scrollTop` (430 px in the runs below) to keep the view, undoing the walk's `scrollTop = 0`.

The walk neither holds that answer (as #2357's `answers` gate does in the sibling walk) nor waits for it. Its `settled()` is two animation frames.

Seen in the #2494 re-gate, gate 1795905931500938120-3b106c8b, as "light-desk: the chip panel covers the first result". That step ran at load1 139, so the race does not need a hot host. Reproduced on main 981f2ec9's page:
- unstarved, 40 of 40 runs passed;
- under a 20 per cent CPU quota, 16 of 18 runs failed, in both interpreter setups. Signatures: "the chip panel covers the first result", "the threads chip says '5 in threads'" and "the main chip says ...".
- A diagnostic copy showed the search request in the failing runs only. Its polling showed both the union counts and the shifted `scrollTop` held, unchanged, for 5-10 s.

# Design

- Test-only. Hold the server's answer through the bucket checks with the fake's `answers` gate (#2357). Alternatively, wait for the answer and expect the union counts. Either way, the walk decides which state it checks.
- Settle on a stable layout (consecutive equal samples, as #1512's `settled()` does), not two frames.
- The page is right in both states; no product change. No wall-clock budget (owner rule 346).

# Acceptance Criteria

- The walk passes under a CPU quota of 20 per cent of a CPU, where it fails today, and on a busy host.
- Its checks name which state they check (before or after the server's answer).

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), from the classification of the #2494 re-gate's reds: not caused by #2494, it fails the same way without the direct interpreter. The fix follows #2494, with #2525 and #2526.

Related:
- #2357: the fake server's answer gate.
- #2525, #2526: the other test-side page races found the same day.

## Resolution

Fixed in 794b8244 (`vibe-talk/tests/search_bucket_pinned_browser.py`, test-only), gated as 7500f47c: gate 1795917289002750373-b71ef3b4 (full selection), where `vibe-talk.check.search-bucket-pinned-browser` passed.
- What changed:
  - The walk waits for the union, 2 in main and 5 in threads, once the page's 400 ms-rested server ask has answered, and judges that.
  - It waits for a still list before the geometry check, which is now a condition wait.
  - Every until's bound is the hang backstop.
  - The docstring's counts follow the fixture.
- Evidence on main 86b0ebb5's page:
  - Under a CPU quota of 20 per cent of a CPU: fixed 6/6 passed; main's walk failed 2/2 (16/18 in the classification runs).
  - Unstarved: 16/16.
