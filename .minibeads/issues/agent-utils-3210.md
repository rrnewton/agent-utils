---
title: 'vt-reader-mic-toggle: the reader reply listening indicator is a mic toggle'
status: closed
priority: 0
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-12T17:22:00-05:00
updated_at: 2026-12-12T17:39:34-05:00
closed_at: 2026-12-12T17:39:34-05:00
---

# Description

Owner, 2026-12-12 5:22 PM ET: "that little indicator... that says listening to you needs to also be a button... There needs to be a way to turn off the microphone active State".

# Design

The indicator is an in-flow 44px aria-pressed Listening / Mic off button. Aborting keeps the words already heard and ignores late results, resuming starts fresh, and focus-out or close stops the microphone.

# Acceptance Criteria

- Tapping the listening indicator turns the microphone off without losing the dictated words, and tapping again resumes.
- Late recognition results after an abort don't land, and closing the reply stops listening.

# Notes

Restored in tracker bookkeeping: the work shipped under this number but no issue file ever reached main, so this file is written from the shipping commits and the changelog, not from a recovered original. 'created_at' is the owner's ask where that's known and 'closed_at' the last shipping commit. Shipped means code on main; no deploy is claimed here. Shipped in 7a9a4eec6a ("vibe-talk: make the reader reply listening indicator a mic toggle"), whose body says red first, browser react walks and voice_page 2798/2798; vibe-talk/CHANGELOG.md 0.4.0 names the behaviour without a number. The directive audit cites 7a9f58e0b2 for this, which is a different commit ("a colon clause is not a title"), so don't copy that sha.
