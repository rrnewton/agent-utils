---
title: 'r4-walk-theirs-snapshot-race: the R4 walk snapshots the held hits before an island fill it asked has answered, so under Theirs it can expect cards that have become rows'
status: closed
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-30T12:43:00-05:00
updated_at: 2026-12-03T10:19:00-05:00
closed_at: 2026-11-30T15:21:00-05:00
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

2026-12-03 (cl-flaketriage), on watch: one recurrence after the fix. `vibe-talk.check.search-hits-islands-browser` failed on a gate of 245c1f780a, a head that contains b624d4596, on 2026-12-01 at about 8:00 PM ET, with this issue's form: "desk-1280: Theirs: 23 far cards stand, not 25 (extra [], missing ['740', '780']; of the missing, held as rows now ['740', '780'])". It came in a high-load hour: that same head's `rust.agentctl.test` ran out of its CPU budget then. It is the only recurrence among the retained reds (frequent-red-steps triage, 2026-12-03). The issue stays closed. If it fails this way again on a head with b624d4596, reopen it or file a follow-up. No known-red entry.

## Resolution

Fixed on main as b624d4596 (test-only, no deploy). It was gated as afa48f1de: a path-selected pass, 252 steps, nothing failed, incomplete or known-red, with the R4 walk among them.

A correction to the Description: the step is in the R4 walk's filterwalk scene, at its author-filter steps (Mine, then Theirs and Everyone). It is not in the author scene, as this issue and my classification first said.

The cause, now seen rather than inferred:
- In the filterwalk scene the walk taps a seam up to twice before the filter steps. In practice these are far cards' seams, whose growth reads around the hit (+-10).
- It counted a read once ASKED, and snapshotted the held hits after settle() alone (four still frames), which never waits for the read's answer.
- With the fix, every default run reports "phone-412: filterwalk: grew 760 under Mine, 2 island fills, then Theirs (the hits held as rows, 340, 380, standing as rows)". 340 and 380 are exactly the cards missing in 790b30045's red, so the reads that bring them in are the ones the racing snapshot missed.

The fix (tests/search_hits_islands_browser.py):
- The fake logs "around-answered" for every around read: an island fill's and a far card's growth. count("around") does not match it.
- After a tap that asked reads, the walk waits until every read asked has answered (a check fails loudly if one never does), then until no island seam is busy, then settles. Only then does it snapshot the held hits.
- A failed card check names which missing cards are held as rows.
- The shipped walk adds no timer and no wall-clock wait (rule 346).

The acceptance criteria:
- The default walk (every scene, phone-412, desk-1280 and desk2-1920) passed 3 of 3 at load1 156-164, and in the gate.
- Negative A, a scratch copy run with --profiles phone --scenes filterwalk: the wait removed, the reads' answers held until just after the snapshot, then landed before the filter steps. It fails deterministically: "phone-412: Everyone: 48 far cards stand, not 49 (extra [], missing ['320']; of the missing, held as rows now ['320'])".
- Positive B, a scratch copy with the fix and the same hold, passes. Its hold is released by a timer inside the scratch copy only; the shipped walk does not depend on it.
- Disclosed: my first negatives ran the author scene, never reached the patched block, and proved nothing. The first form of the wait counted only island fills' answers, so in filterwalk only its busy-seam wait protected it. Both were caught before the gate, and the fix was reworked to its landed form.

Also in the same commit (test-only): tests/slack_live_ingest.rs's comment "max_days = 14, as on the live instance" was stale. It now says that was the live instance's config before its full-history backfill (`#595`).
