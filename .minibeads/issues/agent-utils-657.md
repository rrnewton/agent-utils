---
title: 'thread-reference-links: Slack thread links become in-app jumps that fit the current view'
status: open
priority: 2
issue_type: feature
labels:
- vibe-talk
depends_on:
  agent-utils-624: blocks
created_at: 2026-10-28T15:37:24.070292097+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[opus 5.5] Owner 2026-10-28 11:13 ET: a thread reference (permalink to a thread or any message in it) jumps in-app: Threads and Two-column views to the thread's card (scrolled, highlighted); All (chronological) to its root message; Main to its drill-in. Back returns. Extends #543 in-app message links. After #624 voice-page-modularity.

# Notes

[spacecraft-preview] Thread references do jump in-app now, but not by fitting
the current view. A :thread: reference opens the thread view with the root
highlighted, or the right column in two columns, and Back returns — that's
what the owner asked for in #1889, so the card-in-Threads and root-in-All
variants here look superseded rather than missing.

What remains is the choice #1889 deliberately left open: a pasted Slack
permalink to a root that has replies still jumps as a plain message, because
render.rs grants thread intent only to a label that's a thread reference
resolving to that root. This issue asked for permalinks to a thread or any
message in it to jump as thread references. Someone should either build that
or get the owner's word that message semantics are right for pasted links.
