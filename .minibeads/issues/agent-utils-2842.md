---
title: 'thread-card-binding-discuss-visible: keep the bound-agent marker clear of the Discuss overlay'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
created_at: 2026-12-05T22:15:00-05:00
updated_at: 2026-12-05T22:15:00-05:00
---

# Description

Follow-up to #2812 vibe-talk-thread-card-bound-agent (Part A landed). On the
open-thread header card, the `@agent` binding marker sits in its own column
just left of the reply count, at the card's right edge. When the Discuss
panel is open it overlays the right side of the thread column, so on the
laptop profile the marker — and the count beside it — are covered and cannot
be seen. The Part A evidence still for the Discuss-open, keyboard-open state
(dark, laptop profile) shows the header card's title and age, with the
marker and count under the Discuss panel.

The count's occlusion predates #2812: the count has always sat at the card's
right edge. What is new is that the binding state — the fact the owner asked
to see without scrolling to the thread root — is now also hidden in exactly
the state where the owner is reading about the thread in Discuss.

The evidence scene for this state does not catch it: its marker expectation
asserts the marker is not hidden in the DOM and that its rendered text ends
within the gap of the count, but never that anything is actually visible on
screen. Geometry passes under an overlay.

# Design

Keep the header card's marker and count clear of the Discuss overlay while
the panel is open. Candidate shapes, to settle in design:

1. While the Discuss panel is open, reserve inline-end space on the header
   card equal to the panel's overlap, so the marker and count end before the
   panel's left edge. No layout change when the panel is closed.
2. Move the marker into the card's left cluster (after the age) while the
   panel is open. Changes reading order between states; less preferred.
3. Narrow the thread column while the panel is open so the card itself ends
   before the panel. Wider blast radius (replies rewrap).

Option 1 keeps the marker where the owner asked for it (left of "N replies")
in every state and touches only the header card when it carries a binding.
The reserved space must follow the panel's real overlap per profile,
including the phone profile where the panel may cover most of the width; if
no room remains for the marker at full text, it ellipsizes as it already
does.

Page UI rules govern: no reflow or height change of the header card between
panel-open and panel-closed states beyond the reserved inline-end space,
and no new layout jump (cite the rule numbers when implementing).

# Acceptance Criteria

- With Discuss open, on phone and laptop profiles, light and dark, keyboard
  open and closed, the header card's binding marker is visible on screen
  (not merely present in the DOM) for pinned and superseded states.
- The Discuss-open evidence scene gains a visibility assertion that fails
  when the marker is occluded: for example, `document.elementFromPoint` at
  the marker text's centre resolves inside the marker, or the marker's rect
  does not intersect the Discuss panel's rect. The assertion must be red on
  the pre-fix tree.
- SHOULD: the occlusion-aware visibility check lands as a shared helper in
  the screenshot harness, and scenes where an overlay can cover a checked
  element reuse it instead of rect geometry alone. At minimum, the
  Discuss-open scene uses it; a sweep of other overlay-adjacent
  expectations is welcome but not blocking.
- The existing geometry assertions (marker ends within the gap of the
  count, no horizontal page overflow) still pass in the binding scenes.
- Header card height is unchanged between panel-open and panel-closed.
- Screenshot evidence for the Discuss-open states is re-shot and reviewed.

# Notes

- Found in review of the #2812 Part A evidence stills, 2026-12-05.
- The scene's occlusion-blind assertion is part of the gap: geometry checks
  (`getBoundingClientRect`, Range rects) cannot see an overlay. The fix
  should add the visibility check, not only move pixels.
- No new upstream reads; display only, as in #2812 Part A.
