---
title: 'bridge-gutter-phone-tap-return-flake: bridge_gutter_browser phone-412 reports that a tap on the bridge did not go back to the thread card, red on 3 of 400 gate rows on unrelated trees'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-28T18:55:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
---

# Description

`vibe-talk.check.bridge-gutter-browser` (`vibe-talk/tests/bridge_gutter_browser.py`) failed in the owner gate on 1642e44d (2026-11-28, run 1795907040322544308-34cbc38b; a test-only change to `search_close_browser.py`, which passed):

    File "vibe-talk/tests/bridge_gutter_browser.py", line 195, in walk
        desk.wait_for(f"""() => {{ const area = document.getElementById('side-scroll').getBoundingClientRect();
    File "vibe-talk/tests/two_column_browser.py", line 333, in wait_for
        check(bool(self.page.evaluate(condition)), f"{self.label}: {why}")
    AssertionError: bridge-gutter-phone-412: a tap on the bridge did not go back to the thread's card

It was red on 3 of the last 400 gate-ledger rows (4a0f6bf7, 7c346872, 1642e44d), all on trees that do not touch the thread bridge (the first two before #2490 existed). It passed in the a8e3cbfa row, and in a solo exclusive rerun on the unchanged 1642e44d (run 1795910122297596106-d637a3fc).

What the walk does at that point (phone 412, touch): it scrolls the thread's last reply row to the end of the side list, settles two frames, checks the premise that the thread's card is above the list's top, finds a spot on the reply bridge that is on screen, and taps it. It then waits, polling every 25 ms up to the hang backstop (`browser_waits.HANG_BACKSTOP_MS`), for the thread's card top to stand within [area.top - 1, area.top + 20] of the side list. The failure means the card never reached that band within the backstop.

Not known: whether the tap missed (the spot was computed before a late layout change moved the bridge, as in #2526), the tap landed but the page's scroll-to-card did not happen or was undone (a page bug), or the card settled just outside the 20 px band. Only the 1642e44d log is kept; the other two rows' logs are no longer in the kept stores.

# Design

Classify first, the way #2525 and #2526 were:
- Reproduce on main's page: the step alone, many runs at load, and under a CPU quota (`systemd-run --user --scope -p CPUQuota=`).
- Instrument a failing run: record the bridge's box when the spot is computed and at the tap, the element at the tap point, whether the page's back-to-card handler ran, and the card's top over time after the tap.
- If test-side (stale coordinates or an early tap): wait for the bridge's box to stand still over frames before computing the spot, assert the element at the spot is the bridge, and keep only the hang backstop as a bound (owner rule 346).
- If page-side: file or fix the page bug with a negative control that fails on main.

# Acceptance Criteria

- A written classification (test timing vs page bug) with the reproduction counts, load1 per run, and the instrumented evidence.
- After the fix, the step passes under the CPU quota that reproduced it and on a busy host (load1 >= 237, recorded), and a forced stale-spot or forced late-layout negative control fails with a named message instead of a timeout.

# Notes

Allocated by the lead coordinator on 2026-11-28 during the #2515 gate triage (unassigned); the rerun passed and the liaison cleared that landing. Related: #2525 (scene 43 landing light timer), #2526 (read-pause walk tap measured before a start-follow moved the list), #2463 (search-typing-stays desk Discuss recurrence, the other red in the same gate).
