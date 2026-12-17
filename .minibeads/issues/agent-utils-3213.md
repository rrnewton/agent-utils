---
title: 'vt-android-quote-reply: the Quoted reply chip acts on a finger way down'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
created_at: 2026-12-14T05:04:49-05:00
updated_at: 2026-12-14T16:57:07-05:00
closed_at: 2026-12-14T16:57:07-05:00
---

# Description

On Android Chrome a tap on the Quoted reply chip collapses the selection and may send no click at all, so the tap was eaten and the quoted reply never opened.

# Design

Touch and pen pointerdown open the reply with the held selection snapshot, and the click that follows is claimed so it can't act twice. Mouse and keys are unchanged. The touch doesn't stop propagation, because the quote chip's touch still has to pause a playing read.

# Acceptance Criteria

- A finger tap on the chip opens the quoted reply even when Android collapses the selection and sends no click.
- The same touch still pauses a playing read, and mouse and keyboard behaviour doesn't change.

# Notes

Restored in tracker bookkeeping: the work shipped under this number but no issue file ever reached main, so this file is written from the shipping commits and the changelog, not from a recovered original. 'created_at' is the owner's ask where that's known and 'closed_at' the last shipping commit. Shipped means code on main; no deploy is claimed here. Shipped in f9d2cc6c5b (vibe-talk 0.5.4, red touch scene first, full voice_page, layout and screenshots green) and 516c227b0e (0.5.8), which fixed the gate red the first commit left. Both changelog entries cite this number. The directive audit never mentions #3213, so I have no owner wording or time for the ask; 'created_at' here is the first shipping commit rather than a guessed ask.
