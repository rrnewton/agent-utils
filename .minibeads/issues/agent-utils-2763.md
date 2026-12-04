---
title: 'vibe-talk-412-pill-and-reading-text-truncated: at 412 px the freshness pill''s text and the reading-note sentence are cut off'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- page
created_at: 2026-12-04T00:14:00-05:00
updated_at: 2026-12-04T00:14:00-05:00
---

# Description

At 412 px wide, the freshness pill's text is ellipsised and the reading-note sentence is truncated. Both are existing copy from #2582 and #2624. Seen in a design review of #2648 on 2026-12-03.

# Design

- Copy that fits at 393 and 412 px, or a two-line layout, that hides no text.
- Small page change.

# Acceptance Criteria

- At 393 and 412 px the pill and the reading note show their whole text.
- Stills show it on phone and desktop, in light and dark.
- The page tests pass.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-04 by cl-flaketriage in the reserved-number batch. Unstaffed. Related: #2582, #2624, #2648.
