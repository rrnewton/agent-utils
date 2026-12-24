---
title: 'collapse-anchor-settle-room: the collapse walk settles on the first row alone, so a jump chip decided after its scroll moves the room the fold just measured'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-12-24T03:07:00-05:00
updated_at: 2026-12-24T03:07:00-05:00
---

# Description

`vibe-talk.check.collapse-anchor-browser` (`vibe-talk/tests/collapse_anchor_browser.py`) went red in a gate with the collapsed giant 16 px off center, against a 2 px tolerance the walk usually meets by a wide margin. Half the chips' row is what 16 px is, and the code says how it happened.

The walk's `settled()` watched only the first on-screen row's place and the scroller's position, sampled 100 ms apart. The walk scrolls into the giant by writing `scrollTop` itself, and that scroll earns the jump-to-newest chip: the reader stands far past the scrollback line. The page decides the chip in the scroll's rendering update, the list's resize observer puts its own decision in the task after that, and the chip's count of the rows below settles in a frame of its own. On a loaded host the row can stand perfectly still through two of the walk's samples while none of that work has run. The walk then presses the fold, `preservingScrollCentered` centers the row in the room the pane measured before the act — a room with no chip over its foot — and renders the jump chip on its way out. The room the walk samples afterward has the chip in it, so its center sits half a chips' row above the one the fold aimed at.

# Design

This is a walk fix, and the reasoning matters because a product change looks tempting. The chip wasn't earned by the collapse. The walk's own scroll earned it, and then the walk pressed the fold before the page had run the work that scroll set in motion, through a scripted click on a control standing off screen. A reader can't act in that window in any way this fixture shows, and the fold holding the act to the room that stood when it began is the policy #1215 collapse-anchor-below delivered, not a defect in it.

The residual product question is narrower and isn't this red: where a collapse itself changes the chips — the foot gap it leaves, or a label that rewraps the row on a phone — the collapsed row can end that much off the room's final center. Re-centering after the render would need its own design, because the scroll write can change the chip that prompted it, and the foot keepers have claims on the same list. Nothing here decides that either way. It wants a sighting in real use, not a gate flake's momentum.

So `settled()` now waits for the whole room, by condition:

- Each sample first flushes two frames, a task, and another frame. Stillness without the flush proves nothing, because a chip that hasn't been decided yet looks exactly as still as one that's standing there. No sleep decides anything; the hang backstop only bounds a wedged page.
- The sample carries the first row and the scroll, the scroller's box, the pane's head and foot read the pane's way, every overlay by name, and every chip in `#scroll-tools` with its label, since a count changing under a standing chip can wrap the row. Fonts still loading aren't a sample at all.
- Three identical samples in a row are settled. The walk settles before the fold press as well as after it, because the fold measures the room as it stands when it's pressed.
- Every assertion keeps its tolerance: 1 px for a held row, 2 px for the center. The walk's 30 s `STATE_S` also becomes the shared hang backstop, which is this walk's leg of #2707 vibe-talk-walk-state-budget-backstop; its item 4 named this same 100 ms stillness.

# Acceptance Criteria

- `vibe-talk.check.collapse-anchor-browser` passes repeated farm rounds on a loaded host, with the load recorded per round, at both sizes and with the tolerances unchanged.
- A red in any round is read for which part of the room moved, which the settle's failure sample now names, before anyone touches a tolerance.

# Notes

2026-12-24: written light, from the gate red and a reading of `scrollkeep.ts`, `folding.ts`, `listwatch.ts`, and the pane geometry in `keyboard.ts`. No browser ran for it locally, so the acceptance above is still owed in full and this issue stays open until the farm answers it. The number comes from a survey of this host on 2026-12-24: main's issues end at 3418, committed branches reach 3437, and nothing uncommitted in any worktree here claims 3438 or above. Another host could still have minted it, so whoever assembles this should check before landing and renumber if they have to.

#2707 vibe-talk-walk-state-budget-backstop keeps an unrun branch (`cl-flaketriage/2707-waits`, not on this host) whose item 4 makes this walk's stillness per-frame. This change supersedes the collapse part of that item and will conflict with it; shrink and top-anchor still belong to #2707.

Related:
- #1215 collapse-anchor-below: the three cases this walk proves.
- #2077 vibe-talk-browser-checks-hot-host: conditions, with the hang backstop as the only clock.
- #2707 vibe-talk-walk-state-budget-backstop: the 30 s budgets and the sampled stillness of the other anchor walks.
