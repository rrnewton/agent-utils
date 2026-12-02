---
title: 'search-typing-foot-jump: once in a gate, typing a search moved the phone row being read 110 px at the foot (unreproduced)'
status: closed
priority: 2
issue_type: bug
labels:
- vibe-talk
- search
created_at: 2026-11-28T08:11:00-05:00
updated_at: 2026-12-02T17:00:00-05:00
closed_at: 2026-12-02T17:00:00-05:00
---

# Description

In the owner-priority gate of `#2445` search-clear-two-columns-found-hold (head 7921b0a0 on main 9bf112c0, 2026-11-28 about 7:5x AM ET, load1 300-350), `vibe-talk.check.search-typing-stays-browser` (`#2424` search-view-unstable-while-searching) failed once:

- `light-phone-keyboard-big-foot-slow`, 222 frames: frame 28 (query `need`), the row being read (message 392) moved +110 px on a clamp-bound frame (limit 1.0 px). Clamp-bound moving frames [28, 79]; one hand-over to the next row. The other 21 walks passed (max 0.41 px).

The step log kept only the summary line, so nothing says what moved. `#2445` changes nothing on a phone (its CSS is scoped to two columns; its place-keeper change removes a two-column skip only), so the phone frame runs main's code.

Not reproduced (fixture server; load1 recorded per run):

- that walk alone, alternating: main 9bf112c0 5/5 and 7921b0a0 5/5 pass (load1 317-357); the worst clamp-bound move is 0.25 px, always one frame, at the final settle (about frame 77-85).
- main pinned to 2 CPUs: 4/4 pass (load1 266-278). Chromium CPU throttling 4x and 8x: pass. A 500 ms pause after `need` (the settled pass and its server ask mid-typing): pass, the list grew 596 px at that settle and the row held 0 px.
- the full 22-walk check: main pass (load1 309); another lane's post-deploy run of main: pass (210 frames, 0.25 px).

On a passing trace the walk stands at the list's foot throughout (`scrollHeight - clientHeight - scrollTop` = 0, so every frame is clamp-bound); the fast pass hides rows at `n`..`ne` (35664 -> 3728 px) and hands over 391 -> 392; `nee`, `need` and `needl` move nothing. The first key also adds about 105 px above the rows (height +105, scrollTop +106, compensated in the same frame).

# Design

- Hypothesis: about 110 px of room changed at the foot without the scroll following, either the first key's ~105 px above the rows added again (or late) with no matching scroll, or a foot element of that height (the place-keeper's foot room, the search's foot line) going while the list stood clamped at its foot.
- The walk prints its own trace on failure (this issue's first code commit, gated on its own): every frame where the scroll, the list's padding above and below its rows (head and foot room), what stands above the list and past its foot, the viewport or the row being read changed, with failing frames marked, so the next occurrence names its cause in the gate's step log.
- Fix the path the trace names; until then the walk stays as it is (it caught a real 110 px move once).

# Acceptance Criteria

- The typing walk's failure output carries the per-frame digest (shown with a forced failure).
- When it recurs: the cause named from the digest, a fix that holds the row on that path, and a walk that fails on main before the fix.

# Notes

- Found in the `#2445` owner gate; the table above is from 2026-11-28 7:5x-8:0x AM ET.
- The walk's failure digest, shown with a forced failure (its limits set to 0) on main: the ~105 px the first key adds is content above the list (`logTop` 214 -> 320, the scroll following in the same frame), not the list's own head room (`padTop` stays 0); the hold's foot room shows as `padBottom` (103.75 px at the final settle). So the gate's +110 px at `need` fits that content above the list changing without the scroll following, more than a foot element going.
- The same gate's other load reds (fold-steps, reload-place, view-switch) and this one all passed on its solo rerun (load1 about 127).
- Recurred in the `#2483` labels-redraw-drops-focus owner gate (head bf279a39 on main e278c885, 2026-11-28 1:46-2:14 PM ET, load1 about 270-310; step log kept: `~/.local/state/agent-utils/gate-logs/1795891035335672869-29d79a7a/vibe-talk.check.search-typing-stays-browser.log`), two desk cases, every other case within limits:
  - `light-desk-nokeyboard-big-foot-slow`, frame 8 (query `ne`, no key since frame 5): the row being read (message 392) moved +87.00 px (limit 0.5). The digest: the list grew 509 px (height 2984 -> 3493) and `scrollTop` followed by the same 509 px (2234 -> 2743), while the room past the list's foot (`below`) fell 171 px (446.9 -> 275.9) and the reading row handed over to 388; `logTop` (205.1), `padTop` and `padBottom` (0) did not change. So rows arrived in one frame partly below the row being read while the scroll compensated as if all of them stood above it: the place-keeping, not content above the list, on this occurrence.
  - `light-desk-nokeyboard-big-mid-slow`, frame 9 (query `ne`): the row being read (258) "went with no key typed".
  - Not `#2483` (it changes only the Labels drop-down's redraw, which this walk never opens): the walk passed 3/3 on bf279a39 and 3/3 on main e278c885, run in pairs at load1 235-291 (66 of 66 cases each, worst 0.41 px; these two cases 0.31 px every run).
- Recurred IDENTICALLY in the `#2473` bridge-even-hover-resample gate (head 33f283d3 on main 73345561, a test-only change to the bridge walk; 2026-11-28 5:20-5:55 PM ET; step log kept: `~/.local/state/agent-utils/gate-logs/1795903469679261295-a720c00e/vibe-talk.check.search-typing-stays-browser.log`): the same case `light-desk-nokeyboard-big-foot-slow`, query `ne` (frame 12 this time), row 392 moved +87.00 px, and the failing frame's digest the same to the pixel (`scrollTop` 2743, height 3493, `below` 275.9, `logTop` 205.1, the reading row handed over to 388). The same case, the same 87 px and the same layout numbers in two gates of unrelated changes: a reproducible path under gate load, not noise; the next step is to drive that case's rows-arriving frame on purpose (hold the search answer, then release it while the walk stands at the foot).
- Cause named 2026-11-29 (mu-typingstays, CPUQuota reproduction): the settled pass's seam draw stamps `data-seam` room (36 px, `--seam-room`) on every standing row in one frame; the log grows 680 px, 596 of it above the row being read, while the list can only scroll 509 of it at the foot. `keepFilterHold` restored the held row with a bare nudge, the browser clamped the write to the foot, and the row fell the unlanded rest (+87 desk, +104 phone). A page bug (rule 370 / R12), accepted by the liaison (1298) on the owner fast track. Fix: a kept hold whose place is out of reach is held with the room the list lacks (`holdRowAt`), as `placeFilterAnchor` already did (`#2346`); a reachable place is nudged as before.
- Recurred again in gate 1796058729098010074-61abfe36 on 0bce05935 (`#2426` R5a, no page logic; 2026-11-30 12:48 PM ET; liaison 1332): `light-desk-nokeyboard-big-foot-slow-discuss`, frame 8 (query `ne`), row 392 moved +87.00 px, numbers identical to the earlier desk hits (scrollTop 2234 -> 2743, height 2984 -> 3493, reading row handed 392 -> 388). Fifth gate occurrence; the gate log is copied in the lane evidence (`gate-1796058729098010074/`). The fix covers this Discuss profile unchanged (3/3 runs at CPUQuota 25% on the fixed tree, worst 0.34 px).
- The three known-red signatures filed for this issue are retired when the fix lands. From then on this failure must go red wherever it appears: a recurrence is a regression, not a known red.

## Resolution

2026-12-02: closed. Landed on main as 91834ae5a (a kept filter hold lands its row even where the list cannot scroll to it) and 04b704d28 (follow-newest scenes for the typing walk). The fix is live on the team's vibe-talk instance since 4:56 PM ET 2026-12-02 (release d1bcbd04, deploy acf78340 -> d1bcbd04; liaison verified). As noted above, a recurrence of this failure is a regression, not a known red.
