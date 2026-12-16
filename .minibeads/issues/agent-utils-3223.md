---
title: 'vibe-talk-who-nested-bullets: nested bullet hierarchy renders with its indentation'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
labels:
- vibe-talk
created_at: 2026-12-16T18:50:25.307311945+00:00
updated_at: 2026-12-16T18:50:34.619684502+00:00
---

# Description

[galaxy vt-snippet030] Second owner UI P0 from the lead, via au030-coord: vibe-talk doesn't display !who nested bullet hierarchy correctly, although the Slack text has coord7n -> rblead030/seats -> grandchildren with indentation and changing bullets. Reproduce from that shape, fix nested list rendering, stills phone and desktop. Agentctl is separately removing the legend and fixing stale effective-tree placement, so the page rendering is vibe-talk's alone. Find a real !who message in the cache if possible, and use its exact text as the fixture.
