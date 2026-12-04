---
title: 'vibe-talk-navigator-composer-transport-target-sizes: navigator, Discuss composer and transport targets below the size and spacing rules'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- ui
created_at: 2026-12-04T05:00:00-05:00
updated_at: 2026-12-04T05:00:00-05:00
---

# Description

From the independent advisory UI review of the #2625 re-shoot (ui-review-r2, 2026-12-04; 8 of 40 matrix cells viewed, pixel boxes in that review's REVIEW.md). Nine rows, all pre-existing — none is caused by #2625, whose change alters no layout:

- R9 (targets at least 48x48 CSS px, at least 8 px between targets): the floating navigator's Auto/React and arrow circles are about 38 px with 4-6 px gaps on laptop (119 dark and light, 134 light); the section chips are about 33 CSS px high on android-412 and about 20 CSS px on laptop (119 both themes); the Discuss composer's Save draft and Send are each about 30-35 CSS px high stacked (73 dark).
- R9 (no overlap between targets): the floating search circle overlaps the top message card and partly covers its "..." button on android-412 (73 dark).
- R3 (one primary/filled button per screen): Pace and Read are both large filled-blue buttons of equal prominence (47 dark, 73 dark); in the playing toolbar Pace (filled blue) plus Stop and Pause (both filled orange) are three simultaneously filled transport buttons, with filled React and a filled section chip in the same toolbar on the phone (all four viewed 119 cells).

# Design

- Raise the navigator's controls to at least 48 px tall/diameter with at least 8 px gaps, growing the pill rather than shrinking labels, with identical geometry in light and dark; confirm the 135 "after" state reaches the same.
- Make the section chips at least 48 CSS px high, or document a hit area of at least 48 px that exceeds the visible chip.
- Give the Discuss composer's Save draft and Send each a row of at least 48 CSS px (side-by-side full-height buttons or a taller stack).
- Move the floating search affordance clear of card actions, or fold it into the header row, so no two targets overlap.
- Keep only the state-relevant action filled in the playing toolbar (Pause while playing) and render Pace/Stop/React tonal or outline there; demote one of Pace/Read (and Back) in the bottom transport so one filled primary remains per screen.
- Evidence per the owner-UI flow: the same matrix states re-shot, with the advisory design review over them.

# Acceptance Criteria

- Every target named above measures at least 48 CSS px with at least 8 px between adjacent targets, in light and dark, on android-412 and laptop-1280, by the re-shot matrix.
- No two targets overlap in the named cells.
- One filled primary per screen in the named cells; the playing toolbar keeps only Pause filled while playing.
- The 135 navigator "after" state is viewed and meets the same sizes (it was not viewed in the source review).

# Notes

Filed 2026-12-04 by mu-blockzero for coordb (number reserved by coordb). Source: the independent advisory review of the #2625 re-shoot, ~/agent_scratch/mu-blockzero/ui-review-r2/REVIEW.md (9 violation rows; pixel boxes there; crops were not made). Unviewed in that review: states 74, 75, 77, 118, 135 and the remaining theme/viewport variants — presence confirmed, not passed. Related: #2625 vibe-talk-read-aloud-block0-asked-twice.
