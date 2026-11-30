---
title: 'r4-walk-theirs-snapshot-race: the R4 walk snapshots the held hits before an island fill it asked has answered, so under Theirs it can expect cards that have become rows'
status: open
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-30T12:43:00-05:00
updated_at: 2026-11-30T12:43:00-05:00
---

# Description

The R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`) went red on 2026-11-30 at 12:39 PM ET, in another lane's gate on 790b30045 (a local-ci-hub change on base 74d7d53fe, which touches no vibe-talk path):

    AssertionError: phone-412: Theirs: 23 far cards stand, not 25 (extra [], missing ['340', '380'])

It was raised in `filter_step(page, label, "#author-filter", "data-author", "theirs", theirs_ids - held_hit_ids, ...)`.

The step is the same on that base and on current main:
- The author scene, `filter_step` and `STANDING_CARDS_JS` are byte-identical (git show of 74d7d53fe and of main).
- `#2504` (61709a2ff) and `#2503` (472565284), the only later commits to touch the walk, change neither the island fills nor the author filter.

The race. Right before Theirs, under Mine, the walk taps the island seam up to twice:
- It counts a fill as soon as the around read is ASKED (`api.count("around")` rises).
- It then calls `settle(page)` (`islands_browser.py`), which waits only for 4 frames in which the list's ids and seams do not change. It never waits for the around read's answer.
- It then snapshots `held_hit_ids`, and expects Theirs to show exactly `theirs_ids - held_hit_ids` as far cards.

On a hot host the answer can land after the snapshot. The hits it brings become held rows, which Theirs rightly draws as rows, not cards, while the expected set still names them as cards: "missing", with nothing "extra".

INFERENCE, not proven: that 340 and 380 are hits a late fill brought. The log does not list the held ids at the failure. It fits exactly, and "extra []" rules out the page placing wrong cards.

The page's behaviour is as designed. The defect is the walk's ordering. An intermittent phone "Theirs" red was seen on earlier R4 heads too.

# Design

Test-only:
- After each seam tap that asked an around read, wait for that read's answer to be applied before snapshotting `held_hit_ids`: the fake's answered-around count, as `wait_asked` does for grow.
- Or take the snapshot inside `filter_step` at check time.
- On a failed card check, print the held ids, so a red proves its cause.

# Acceptance Criteria

- The walk waits on the fake's answered-around count (or reads the held ids at check time) before it judges the Theirs cards.
- A failed card check prints the held ids.
- Negative: the old snapshot position, with the fake holding the around answer until after the snapshot, fails the same check deterministically. With the fix and the same hold, the walk passes.
- The R4 walk passes 3 of 3 on a hot host (load1 recorded) on phone, desk and desk2.

# Notes

Classified by cl-loading at coordb's request on 2026-11-30 (read-only: git show and the gate log copy). Number allocated by coordb. Issue file only, landed directly on main after `#2426` R5a's gate. The fix comes as a separate small commit after R5a lands. A red of this step on any vibe-talk gate gets a solo rerun asked of the liaison; there is no exemption by label.

Related: `#2426` (R4), `#2507`, `#2551` (island seams standing in a search), `#2599` (another hot-host test fix).
