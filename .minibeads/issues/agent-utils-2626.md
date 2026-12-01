---
title: 'vibe-talk-found-count-wraps-icon-row: on a desk the settled search count wraps inside the icon row'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- search
created_at: 2026-11-30T22:23:00-05:00
updated_at: 2026-11-30T22:23:00-05:00
---

# Description

At a desk, once a search settles, the found count ("29 found (23 loaded, 6 older)") is squeezed into the narrow slot between the search input and the calendar icon and wraps over four short lines, instead of sitting on one line as it does on a phone. Seen in the `#2463` settled-frame stills (light and dark, both desk forms), in the frames before the search as well as after it: this is standing page behaviour, not a result of the `#2463` change.

# Design

- Put the found count on its own full-width line under the desktop search input, as on a phone, or show it as a short count chip; do not let it wrap inside the icon row. The label-plus-value stays on one line either way (ui-rules R7; the wrap is also the R5 failure mode for a status sentence).

# Acceptance Criteria

- Desk, light and dark: the settled search count reads on one line and nothing in the icon row wraps.
- Phone unchanged (the count already sits on one line under the input).

# Notes

- Found by the advisory design review of the `#2463` stills (fresh pass on the rebased build), which filed it against R7 with crops. Pre-existing: identical in before and after frames, so no change in flight caused it.
