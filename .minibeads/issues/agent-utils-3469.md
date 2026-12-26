---
title: 'system-messages-page: one synced toggle shows infrastructure where it stands'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-25T22:08:52.660386837+00:00
updated_at: 2026-12-25T22:08:52.660386837+00:00
---

# Description

[galaxy-preview mu-bigprogram] Slice four of #3453, page-only because the contract landed first. The toggle syncs in Messages rather than living per device, since it decides how messages are shown.

Toggling isn't a refresh: projections, covers and cursors go, hiding purges the canon explicitly, and system rows never enter the device cache, which makes showing a real refetch by construction. The page also needs a third read state, because not-to-do currently means read.

# Design

System rows are marked in the meta line without dimming, since dimming already means read. Autoplay steps over them in both states, fold-read leaves them alone, and manual read-aloud by id still works because the owner asked for that message.

Page-only holds because the contract slice did the server's share in advance. The synced key `vibe-talk.voice.show-system-messages` already sits in Messages in both lists, off unless it says `"1"`, and nothing reads it yet; the page translates the toggle into `include_system=true` on its REST reads and stream attaches and omits the flag when the toggle is off. Layout's bit 9 was reserved in the same slice, so a shown placeholder carries its third read state without a validator change breaking an open tab, and the capability it gates the toggle on turns true in #3468.

# Acceptance Criteria

- Phone and desktop stills in both themes show the toggle and the shown thread, with BUILD.txt.
- Page tests cover autoplay, fold-read, unread navigation and a late answer not putting hidden rows back.
- An older server without the capability doesn't leave the toggle silently doing nothing.
