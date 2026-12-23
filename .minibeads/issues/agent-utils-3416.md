---
title: 'reverse-autoplay-unread: backwards autoplay never reads archived messages, and Back at the top lands on the previous unread'
status: open
priority: 0
issue_type: bug
assignee: mu-bridgewarn
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-23T23:57:29+00:00
updated_at: 2026-12-23T23:57:29+00:00
---

# Description

[galaxy-preview mu-bridgewarn] The owner reported this at priority 0
(chat 158): "Something is wrong with the backwards autoplay mode. I got
to the end of the transcript normally and it gave me the nice banner
to one click reverse the autoplay direction. That's great but it
started reading messages that are already archived. I clearly saw
them as having the button to unarchive in the upper right corner. I
kept pressing the left arrow to try to exit my current message and
go to the next unred one and it didn't work. It kept going to already
read messages."

His semantics, in his words: the left arrow in backwards autoplay
should match the right arrow in forward — it exits the top of the
current message and goes to the previous unread one, starting at its
top, because reading naturally goes forward. It doesn't mark the one
scrolled past as read, since only its first paragraph was heard. K
back presses jump K unread messages back, while forward presses go
chunk by chunk through each message and mark it read past the end.

# Design

Two paths read archived messages, and the fix names both. Back walked
`#2623`'s finished trail, which is archived by construction and stays
standing through a banner switch; in reverse it now asks the sweep
for the nearest unread row above instead, and with nothing above it
stays rather than falling through to the trail. Forward and manual
reads keep `#2623` exactly. The sweep itself could also carry
archived messages beside unread ones — a grouped row read whole, or
an archived root whose thread holds unread replies — so an autoplay
row is readable only for its unread messages, and only those play.

A card whose root is archived therefore isn't swept at all, since its
unread replies aren't loaded as messages to speak. That keeps the
promise the owner asked for (never archived) at the cost of leaving
such a thread for a tap, which is the direction this page fails in.

# Acceptance Criteria

- A banner switch backwards with archived messages intervening lands
  on the nearest unread, and Back keeps skipping the archived ones.
- K Back presses at the top land K unread messages back, each at its
  top, marking nothing read; nothing unread above stays put.
- Forward goes chunk by chunk and marks read only past the end, and
  the `#2623` trail tests still pass outside reverse.
- Cold review, then focused farm and stills. No gate or deploy.
