---
title: 'reload-place-hot-load-drift: reload_place_browser lost the scroll anchor by 162 px on a busy host during a gate and never settled; not reproduced at load1 130'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
- owner-ui
created_at: 2026-11-27T06:48:00-05:00
updated_at: 2026-12-02T17:42:00-05:00
---

# Description

`vibe-talk.check.reload-place-browser` (#1849 vibe-talk-reload-keeps-view-and-place) failed in the owner gate on #2351 vibe-talk-read-strip-foot-reader-moves (head 48d31adf on main 1347494d, 2026-11-27 about 6:20 AM ET):

`phone: the anchor moved: {'id': '1000000000000000026', 'top': 90.625, ...} -> top -71.671875`

The anchor row ended 162 px up from where it stood before the reload. The whole check took 125 s: its poll for the kept place ran to the 120 s hang backstop, and the anchor never settled. Load1 around the step was about 170-198, with 2 gates running (from neighbouring step logs: the client-perf baseline at load1 198, the fold-latency loadavg 135/170/173).

A second sighting, with the same numbers: the owner-priority gate of the #2730 hotfix (head 279689fd0, main at fc18de48a, 2026-12-02 between about 4:20 and 4:50 PM ET) failed this step with `phone: the anchor moved: {'id': '1000000000000000026', 'top': 90.625, ...} -> top -71.671875`. The step took 123.5 s, so its poll again ran to the 120 s hang backstop. Its one solo rerun on the same tree passed in 9.0 s. The before-reload top (90.625) and the final top (-71.671875) match the first sighting exactly. That suggests one fixed wrong end state rather than random drift (an inference, not yet traced). Load1 for this run was not recorded.

The working hypothesis is a race on the reload and restore path, or in the check itself, under load. It is unproven: none of the local runs below were hot (load1 128-158, under the 237 that counts as hot). Two facts point away from #2351:

- The before-reload anchor stood at top 90.6 in the failing run. In every local run it stood at 76.9, so the page was already 13.7 px off before the reload.
- #2351's change only runs when the read strip's measured height changes. A ResizeObserver probe in a copy of the check logged exactly one strip report after the reload on both trees: height 0, hidden. So that code never ran.

Not reproduced at load1 128-158 (not hot), each tree from its own release build: base 1347494d (live) 13/13 green (5 one at a time, 8 at 4 in parallel), and 48d31adf 13/13 green, 4-6 s per run. Base never failed either, so no live regression is confirmed.

# Design

- Reproduce on base under a real hot load (load1 at or above 237, or while a full gate runs), recording load1 for every run. Hook `#scroll-area` scrollTop writes (a stack per write) and the session restore (when the kept anchor is read and applied), from the scroll before the reload to the end of the poll.
- Name the cause from that trace: which writer moved the list after the restore, or which state put the before-anchor at 90.6.
- Then, under owner rule 346 (gating checks are robust on a busy host): fix the check or the page code, whichever is wrong, with waits on events and conditions and no wall-clock budget. If neither can be made robust soon, disable the check from the gate with this issue tracking its return.

# Acceptance Criteria

- The cause named here from a trace, with a negative control that shows the failure on demand (for example a delayed restore or a late writer).
- The check green 10 times in a row with load1 at or above 237 (hot) for each whole run, load1 recorded per run.

# Notes

Filed at the coordinator's request (issue file only). The one exclusive owner rerun of the step on 48d31adf passed (4.2 s), and #2351 landed on it (39c0d887); the drift itself is still unexplained. Related: #1849, #2077, #2351, #2354.

Analysis, 2026-12-02 (code reading and records only; no browser run, since /data was under the disk floor). **Not load drift: a deterministic path.**

- *The records.* The message is on record for four reds, all identical to the digit, all in the phone profile: 11-27 on #2351's gate (48d31adf), 11-28 on nightly main, 11-28 on #2469 form B's gate, and 12-02 on #2730's hotfix gate (279689fd0). Each reads anchor `...026`, before top 90.625, after top -71.671875 (a jump of -162.296875 px). The gate ledger has 13 reds of this step since the walk last changed (11-21, about 4:48 PM ET). Only the reds named here have a surviving message; the other logs were pruned.
- *It settled, at the wrong place.* The poll ran to the 120 s hang backstop (125 s and 123.5 s), and the final top was the same to 1/64 px on two heads five days apart. So the row rested at that place for about two minutes; it did not drift. The Description's "never settled" is wrong in that sense.
- *What the walk compares.* `before` is read once, right after the search is cleared, with no settle after the clear. The wait before the reload only checks that the record holds the anchor's id, not its offset. The page saves a place as {anchor, offset} (`holdChannelPlace`), with the anchor taken from `captureScroll`. That takes, in this order, a jump's landed row, the row a filter change holds (`#243`), the search walk's chip, and only then the top row, at the moment the note is written. It restores the place with `returnToSavedPlace` (anchor at `listPlaceTop + offset`). So the saved offset can belong to a different moment, or a different rule, than the walk's `before`. Neither record prints the saved place, the frames, or what loaded in between, so the comparison coordb asked for cannot be made from them.
- *Heights.* No fixed CSS height on the 412 px phone matches 162.3 px (or the 13.7 px gap between 90.6 here and 76.9 in calm runs). Checked: the search head room is 106.2 px (`padding-top` at 401-480 px), plus 105.6 px while `data-bucket-head` stands (211.8 px); the freshness pill is 26 px; a toggle is 44 px. Message rows depend on their text and can only be measured in a browser. Two rows of about 81 px each is the remaining candidate, unmeasured.
- *Next.* One focused instrumented run, when coordb says /data allows. It should print the saved place at the reload, `listPlaceTop`, `padding-top`, `data-bucket-head` and the held filter row at `before` and at the note, the restore's target top, and every `#scroll-area` scrollTop write after the reload, each with its stack. It should also force the candidate orderings (the search clear's answer held back; the reopen read before or after `returnToSavedPlace`) to get the failure on demand. If the page restores a place other than the one it saved, or saves a stale one, that is a product bug with its own fix. If it restores what it saved and the walk compared against a pre-settle `before`, the walk must compare against the settled, saved place. That is a correct comparison, not a looser one.
