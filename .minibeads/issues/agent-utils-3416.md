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
updated_at: 2026-12-24T03:57:53+00:00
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
stays rather than falling through to the trail. The mode decides what
Back means however the read was started — a message tapped by hand
counts too — so with autoplay off or forward, `#2623` stands exactly.
The sweep itself could also carry archived messages beside unread
ones, in a grouped row read whole, so only a row's unread messages
play, and the row keeps its landing and its light at the unread part.
A pause travels through all of it, as `#434` has it for a jump.

An archived Main root or card whose thread holds unread replies stays
in the sweep, because a later agent follow-up under an archived root
is an ordinary thread shape and calling that sweep done would be
false. Reaching one opens the thread at its first unread reply, as
the unread chip does, fetching replies no view has brought yet, and
the voice reads on from there. The banner counts such a thread too,
and a root heard out itself offers its thread next.

A thread autoplay opened itself is a diversion, not a new sweep. The
sweep keeps the list, the root or card it left from and its direction;
it hears the thread's unread replies as one unit in their own order,
then comes back and carries on the same way, with the banner measured
over the list behind the thread. Back at the first reply reaches the
older unread outside, held where the read was held. A thread that
arrives read, or holding only the owner's own replies, doesn't strand
the sweep: his replies go read, and the sweep moves to the next row
that way or raises the banner where none is left, without counting
the empty thread again. A thread opened by hand keeps its own sweep.

# Acceptance Criteria

- A banner switch backwards with archived messages intervening lands
  on the nearest unread, and Back keeps skipping the archived ones.
- K Back presses at the top land K unread messages back, each at its
  top, marking nothing read; nothing unread above stays put.
- Forward goes chunk by chunk and marks read only past the end, and
  the `#2623` trail tests still pass with autoplay off or forward.
- An archived Main root or card with unread replies opens its thread
  at the first unread reply and reads from there, by Back, by a natural
  finish and by the banner, which counts it; nothing says the sweep is
  done while a reply stands unread.
- Unread work on both sides of a thread autoplay opens is all heard:
  forward, reverse, Back and the banner, in Main, on cards and in two
  columns, and the banner's count is the list behind the thread.
- An unheld thread that arrives read or own-only marks the owner's
  replies and continues the sweep it interrupted, to the next row or
  to the banner, and it isn't counted again by a later banner.
- A paused reverse Back cues the previous unread held on both voices,
  a mixed grouped row lands on screen and lights its unread part, Back
  marks the owner's own unread read as it skips them, and Back isn't
  dead where no pane holds the current read.
- Cold review, then focused farm and stills. No gate or deploy.
