---
title: 'unread-step-keys: Shift+Up/Down moves the selection to the previous or next unread message'
status: closed
priority: 0
issue_type: feature
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-11T16:08:05+00:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

[opus 5.5] Owner request (reply 378): "when I use arrow keys I step up and down by one message... If I press shift-up / shift-down it currently does nothing. I would like to use shift-up/down to navigate ONLY unread messages. This makes it easier for me to clean out the unreads in a thread."

# Design

- Shift+ArrowUp / Shift+ArrowDown move the keyboard selection to the previous or next UNREAD message in the current view (thread or channel), skipping read ones. Plain arrows keep stepping one message.
- At either end, the selection stays put and a brief "no more unread" hint shows.
- Works under Show and Fold; listed in the shortcuts help.
- The landing scroll goes through the single scroll owner (#1251 scroll-single-owner), with no direct scroll write.
- Owner fast-track: path-selected gate, deployed on landing.

# Acceptance Criteria

- A desktop (1280x800) browser walk over mixed read and unread rows: Shift+Down visits only unread rows in order, Shift+Up goes back the same way, and at the end the selection stays and the hint appears. Plain arrows are unchanged.
- The page suite covers the key binding and the help entry.
- No wall-clock waits in the test (owner rule 346).

# Notes

Resolution (2026-12-09 close pass): `40175a8207` — Shift+Up/Down steps to the previous or next unread message, with end hints, help and a desktop walk. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
