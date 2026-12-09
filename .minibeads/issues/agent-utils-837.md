---
title: 'voice-page-jump-to-reading: a chip that brings the message being read back into view'
status: closed
priority: 1
issue_type: feature
assignee: cl-refactor@devbig030
labels:
- vibe-talk
created_at: 2026-11-03T23:26:28.561473656+00:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

[opus 5.5] OWNER request (2026-11-03): while read-aloud plays (or is paused), the message being read can scroll off screen, and there is no quick way back to it.

# Design

A "jump to message being read" chip, styled like Jump to newest, shown if and only if the message being read aloud is off screen: an IntersectionObserver on the lit row shows the chip when the row leaves the viewport and hides it when the row is visible again; a tap scrolls the row into view, centred. Works with read-aloud playing or paused.

# Acceptance Criteria

- Browser tests: the chip appears when the lit row is scrolled off screen, hides when it comes back, and a tap brings the row into view centred; also with read-aloud paused; phone and desktop layouts.

# Notes

Resolution (2026-12-09 close pass): `b79d51744e` — a chip brings the message being read back into view, playing or paused, centred on tap; `1374d80ca7` later confirms the chip path in a walk. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
