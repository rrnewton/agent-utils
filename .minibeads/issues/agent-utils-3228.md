---
title: 'vibe-talk-glossary-hide-button: Hide beside Glossary, not in a footer'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T22:27:33.824435784+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner UI ask via au030-coord: Hide should be a similarly styled rectangle beside the existing Glossary button on the glossary popup, without the wasted blank space and lower-right footer the popup carries now. Keep the hide behaviour and its tests, take phone and desktop stills in both schemes, and make an actions row or state line with nothing in it take no room at all.

# Notes

Resolution: landed in c045b02920 (vibe-talk 0.9.3).

Hide sits beside Glossary on the glossary popup, as a matching rectangle in the term's row with the X after them, so the popup ends at its words instead of carrying blank space and a lower-right footer. The footer came from an actions row and a state line that held their margins even while everything in them was hidden; neither takes room now unless Ask, Delete or a refusal actually has something to say.

The hide behaviour and its tests weren't touched. The new walk taps a linked term in the real page on a phone and a desk in both schemes and measures the two buttons at the same height, border, radius and type.
