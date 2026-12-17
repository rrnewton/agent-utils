---
title: 'vibe-talk-who-nested-bullets: nested bullet hierarchy renders with its indentation'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
labels:
- vibe-talk
created_at: 2026-12-16T18:50:25.307311945+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Second owner UI P0 from the lead, via au030-coord: vibe-talk doesn't display !who nested bullet hierarchy correctly, although the Slack text has coord7n -> rblead030/seats -> grandchildren with indentation and changing bullets. Reproduce from that shape, fix nested list rendering, stills phone and desktop. Agentctl is separately removing the legend and fixing stale effective-tree placement, so the page rendering is vibe-talk's alone. Find a real !who message in the cache if possible, and use its exact text as the fixture.

# Notes

Resolution: landed in 6d8d354a03 (vibe-talk 0.8.2).

The bridge writes its third level with a variation selector after the bullet, and the renderer wanted a space there, so everything below the second level collapsed into a paragraph with its indents gone. A bullet may wear a variation selector now, and the selector goes with the glyph it dresses.

The fixture is the real cache shape with names neutralised — four levels, four spaces a level — and the Rust test holds every agent at the tree's own depth. Against the real server in Chromium, the walk measures the four indents on a phone and a desk in both schemes. Agentctl still owns the legend and the stale effective-tree placement; this was the page rendering alone.
