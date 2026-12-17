---
title: 'vibe-talk-label-chip-tint: labels stand beside Pinned'
status: closed
priority: 1
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T23:10:34.669571311+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 081 via au030-coord: label chips read as less prominent than Pinned beside them. The CSS said so deliberately, giving labels a plain line border and a transparent wash while Pinned carried the only tint. Give labels the thread colour's tint and coloured border, with the resting hue where a row carries none, and leave Pinned its gold. Stills on a phone and a desk in both schemes.

# Notes

Resolution: landed in ec15d38d39 (vibe-talk 0.9.7).

Label chips carry the thread colour's tint and coloured border where the row carries one, and the resting hue the thread badge falls back to where it doesn't, so a label doesn't read as quieter than Pinned beside it. Pinned keeps the gold, because that colour means something specific.

The labels walk passes on a phone and a desk in both schemes. No new assertion prices the tint itself, so the stylesheet rule is the evidence for the colour and the walk is the regression net around it.
