---
title: 'voice-page-backstage-toggle: hide or show coordinator trace posts per channel'
status: closed
priority: 1
issue_type: feature
assignee: cl-refactor@devbig030
labels:
- vibe-talk
depends_on:
  agent-utils-832: blocks
created_at: 2026-11-03T22:00:33.315356630+00:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

[opus 5.5] OWNER request (2026-11-03 16:29 ET), page work (an owner-requested exception like #819-#821), after the React work: let the owner hide the coordinator's trace posts ("Backstage") from the channel view and from read-aloud. Depends on #832's metadata.

# Design

- Ingest reads the agentctl.trace metadata (#832). Fallback: recognise the daily trace thread by its root ("<agent> main session trace, <date>").
- A menu item "Hide backstage" / "Show backstage", remembered per channel; shown by default until the owner says otherwise.
- Read-aloud skips the trace label line.

# Acceptance Criteria

- Browser test: the toggle hides and shows trace posts and threads, and the choice is remembered per channel.
- Ingest test: the metadata is recognised; the root-title fallback works.

# Notes
- [opus 5.5] 2026-11-03 18:08 ET: the owner REPLACED this toggle plan with a transcript design (hidden by default, a "Transcripts" selector entry, a Raw / Summary toggle with hourly summary cards). A design note in the harness ai_docs comes first and the owner reviews it before code; this issue is folded into that design (see the note, once linked here).

Resolution (2026-12-09 close pass): `7d94969e32`, `797a5ac79c`, `da4d22d978`, `2c61217e32` — closed as replaced: the owner replaced the backstage toggle the same day with the transcript design. #1886 vibe-talk-transcripts-view is closed with all parts landed (trace posts out of Main/All/Threads, a Transcripts view), and #1608 agent-transcripts-timeline holds any remainder. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
