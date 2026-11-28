---
title: 'search-sheet-foot-fade: the search bar sheet foot cuts the row passing under it mid-glyph; a short fade at the foot would soften the cut'
status: open
priority: 4
issue_type: feature
assignee: cl-datehint
labels:
- vibe-talk
- search
- owner-ui
created_at: 2026-11-28T17:56:01-05:00
updated_at: 2026-11-28T17:56:01-05:00
---

# Description

From the `#2490` advisory design review (note A3), accepted by the liaison as a low-priority follow-up (1207).

The open search bar floats over the list. A row scrolled under it is cut at the bar's foot, mid-glyph. Since `#2490`, while the field is focused and empty, the bar's sheet carries the date caption ("Try: after:7d · before:<today>") one line lower, so the cut moves with it.

The worst frame is on a desk with the list at its newest, which is where the owner opens search. There the next row's timestamp and pill bottoms are sliced about 6px under "Try:", behind the sheet's edge and shadow. The bar has always cut rows this way; the caption just puts the cut right under a line of text.

# Design

- A short fade (about 8px, from the sheet's panel colour to transparent) under the sheet's foot, so a row passing under it fades into the sheet rather than being sliced. Keep it to the sheet's width, under its existing shadow, and taking no taps.
- Apply it to the bar whether or not the caption shows, so the foot looks the same in both states and nothing changes as the caption comes and goes (R12: no layout change; the fade floats like the bar).
- Check it against the bucket chips and the link kinds row, which stand under the bar: the fade must never cover them or dim their text.

# Acceptance Criteria

- On a desk and a phone, light and dark, with the list at its newest, the row under the bar's foot fades out instead of being cut mid-glyph, with the caption shown and hidden.
- No control, chip or row moves; a walk asserts the first row stays put (<= 0.5px) with the fade present.
- Screenshot matrix before and after (R16), with the advisory design review.

# Notes

- Filed by cl-datehint at the coordinator's request (number pre-assigned), from the `#2490` design review (A3).
