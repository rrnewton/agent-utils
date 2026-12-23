---
title: 'frontier-top-row: the document player top row is a varying-depth slice through the section tree'
status: open
priority: 0
issue_type: feature
assignee: mu-frontier
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-23T16:21:59+00:00
updated_at: 2026-12-23T16:21:59+00:00
---

# Description

[galaxy-preview mu-frontier] The owner asked for this at priority 0, as the
first part of a document-player request. The top row lists every section
flat in document order, so a deep document reads as one long run of the
deepest sections and the tree's shape is gone. While 13.1.2 is reading, the
row should instead hold its neighbouring siblings 13.1.1 and 13.1.3, an
ellipsis for what lies beyond them, aunts and uncles such as 13.2, and then
the next top-level section 14 whole — without 14.1 or 14.1.1. Many
top-level sections may scroll off either edge, and the backwards side
mirrors the forwards one exactly.

# Design

The row expands only the current section's ancestors. Every top-level
section stands in the scrollable row, unexpanded except for the one holding
the read, and at each expanded level below the top the row shows the section
on the path with its immediate predecessor and successor. A hidden run on
either side becomes one ellipsis, so reading 13.3.4 gives `… 12, 13, …,
13.2, 13.3, …, 13.3.3, 13.3.4, 13.3.5, …, 13.4, …, 14, 15 …` in document
order, where the outer runs are top-level sections scrolling off the row
rather than ellipsis cells. A section at the edge of its siblings simply
has no neighbour or ellipsis on that side.

An ellipsis is a real button, not decoration: pressing it starts reading at
the hidden section nearest the shown window, which moves the window there
and keeps every section reachable by repeated taps, clicks or keys. A
section cell keeps its existing behaviour and starts at that section's
heading, so pressing 14 reads its headers and first chunk in document
order. Because only the read's ancestors expand, 14.1 and then 14.1.1 enter
the row as the reading reaches them.

Two choices the request didn't settle, recorded as choices rather than as
the owner's answer. Ancestors stay as cells of their own — 13 and 13.1 stand
while 13.1.2 reads — because the top level is whole anyway and a parent cell
is how a reader jumps back to a section's start. And the ellipsis applies at
every expanded level, not only to the current section's siblings, since
aunts and uncles are siblings of an ancestor and one rule read in both
directions is what makes the backwards side mirror the forwards one. The
window itself lives in one function, so either choice is a small change if
the owner wants it otherwise.

The section row rebuilds in place when the slice changes, centring the
current section so its context shows on both sides and moving focus to the
same cell or to the ellipsis that now covers it. Reports inside one slice
don't move the row at all. The chunk row below isn't rebuilt or changed here; that's separate work,
and the two meet at assembly if their paths overlap.

# Acceptance Criteria

- The pure model holds the slice at every depth: ancestors only, immediate
  neighbours beside each section on the path, one ellipsis per hidden run,
  all top-level sections present and none of them expanded but the current
  one's, with the backwards side mirroring the forwards one.
- Edges don't invent cells — a first or last sibling, a missing neighbour,
  exactly one hidden section, a short sibling list, the Introduction, and a
  document with no headings each show precisely what exists.
- Pressing a collapsed top-level section starts at its heading and the row
  expands as the read crosses into its subsections, in a real browser by
  click and touch, and arrow keys walk section and ellipsis cells alike.
- Focus and scroll survive the row changing under the reader, and the chunk
  row's cells and targets don't change.
- Focused tests and the full page suite run through the farm route, stills
  cover phone and desktop in light and dark, and a cold review reads the
  finished tree. No deploy or live service is part of this issue.
