---
title: 'vibe-talk-thread-snippet-full-width: the Main thread box shows its whole line, without speaker or tag prefixes'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
labels:
- vibe-talk
created_at: 2026-12-16T18:50:25.302246364+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] OWNER, verbatim apart from two names the client-name check won't carry (the bridge account and the host in the tag, neutralised here): "By the way... I notice one threads that are updated in the Main view (which I barely use) that it shows a SNIPPET of the most recent message in the thread box. > chat-bridge: [host-a worker … But it cuts it off BADLY. If we're going to do that we should use the whole box (rounded rectangle) not have a bunch of whitespace!!! Show as much as you can of one line of the message! Also this is vibe talk so we KNOW when the agent is speaking based on our identity mapping. We also 'know' the convention of starting with a '[who am i]' tag.. I sueggest we cut off both of those and just show the first bit of the message..."

Root, found in the code: `drawThreadChips` in `vibe-talk/web/src/view/channel/replycounts.ts` caps the newest-unread preview at `firstLineOf(..., 38)` characters, including an `author: ` prefix, while the CSS already gives the rounded box `flex: 1 1 6rem` with nowrap and ellipsis. The box was ready to show a full line; the string inside it wasn't.

Deliver: the Main thread box uses its whole width for one line of the newest message, truncating only where the box truly ends. Drop the redundant speaker prefix when identity mapping already says who it is, and drop a leading [who am i] tag, so the snippet starts with actual content. Check Threads cards and other snippet surfaces for the same waste and fix the shared helper if there is one.

# Notes

Resolution: landed in 0c56cd53e1 (vibe-talk 0.8.1), with the walk's own repairs in 788ab2ad82.

The Main thread box uses its whole width for one line of the newest unread reply, cut where the box truly ends instead of at 38 characters in code, and the snippet takes a line of its own under the counts. The coding agent's name and a leading [who am i] tag don't spend that line any more, since the identity mapping already says who's speaking; a person's or an unclassified bot's name stays, because nothing else says who they are, and the label keeps the name either way for a screen reader.

The shared helper is snippetLineOf, which thread card titles use too, so a card no longer opens with a speaker tag either. The picker and collapsed rows didn't cap in code. Measured in Chromium, a phone shows 44 characters of the message and a desk 84, where the old cap left 38 in total with 26 of them the name and tag.
