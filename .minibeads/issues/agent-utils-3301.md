---
title: 'vibe-talk-tiled-unread-view: unread as tiles sized by words, each carrying a summary that fits it'
status: open
priority: 0
issue_type: feature
labels:
- vibe-talk
- ui
- owner-ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-12-10 11:02 ET: a tiled view where "the area of each rectangle represents" the unread words, with targeted summaries sized to each tile. It was the largest new interface idea in that window and it simply wasn't filed, which the December audit found by searching: no issue, plan, or commit on main at `d54e275c88` mentions a treemap or a tiled view.

Direct owner interface requests are P0 under the owner's 2026-12-06 rule, and this one has already lost a week to not existing. The point of the view is triage at a glance. A list tells you what's unread in order; tiles tell you where the reading actually is, and a big tile earns a longer summary than a sliver does.

# Design

Tiles for a channel's unread threads, or for channels themselves, with area proportional to unread words and the existing thread hues carrying identity. Each tile holds a summary generated to a budget derived from its area, so text fills the rectangle instead of truncating into it, and small tiles degrade to a name and a count rather than to illegible prose. Pressing a tile goes to that thread with Back returning to the tiles, following the navigation the other views already keep.

Two things need deciding in the first slice rather than assumed. Summary generation costs model calls, so the design should reuse Discuss summaries where they exist and say when it spends new ones. And tiles must not reshuffle under the reader as messages arrive, since a view that rearranges itself while you read it is worse than a list; new unread should wait for an explicit refresh or settle in place.

Ship a first slice the owner can look at quickly, on focused tests with full CI after it's live, as his rule asks.

# Acceptance Criteria

- The tiled view shows unread with area proportional to words, verified by measurement in a browser walk rather than by eye.
- Summaries fit their tiles at phone and desk sizes, and a tiny tile shows a name and count instead of clipped text.
- Arriving messages don't move tiles under the reader, and a tile press lands in the thread with Back returning here.
- Stills at phone and desk sizes in both schemes accompany the change.
