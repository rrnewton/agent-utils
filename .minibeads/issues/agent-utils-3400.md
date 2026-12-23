---
title: 'document-bookmarks: a bookmark line in the document reader, in Auto''s place while it reads'
status: open
priority: 0
issue_type: feature
assignee: mu-bookmarks
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-23T16:50:58+00:00
updated_at: 2026-12-23T16:50:58+00:00
---

# Description

[galaxy-preview mu-bookmarks] The owner asked for bookmarks inside the
document reader at priority 0. The bottom bar is underutilized near the
hamburger, so a bookmark icon can stand there. With no read standing, a
press finds the first start of a chunk on the screen and puts the bookmark
there, drawn as a similar blue line to the main channel's. With the reader
on, the press puts it right before the chunk that's currently being read
and highlighted. The owner also noticed the control bar disappearing in
document mode while the reader is on, and asked whether the reader's Auto
button means anything in the document view, since there's only one big
document to autoplay. If it's vestigial there, a bookmark button should
replace it.

Auto is vestigial in document view, and the code is unambiguous about it.
Autoplay (`view/voice/autoplay.ts`) sweeps unread message rows in a channel
pane: `nextAfter` finds the finished read among a pane's rows and reads the
nearest unread row below or above it. A document read never asks it. On the
device voice a document heard to its end "archives nothing and goes on to
nothing" (`read-aloud.ts`), the cloud path's Next on the last chunk does the
same, and `readDocument` says a document read never asks after a channel, a
row or reading mode. The only thing pressing Auto during a document read
does today is cycle the device's channel autoplay mode for later, which is
a side effect in a place that can't show what it changed. The hamburger's
Autoplay item already knows this and hides off the channel; the read
strip's button is the one surface that doesn't.

# Design

The disappearing control bar isn't a bug, and it isn't either of the
neighbouring changes it could be mistaken for. On a coarse pointer,
`scrubber-full-width` hides `#control-bar` whenever the read strip stands,
in every view, by the owner's own earlier request that a read playing has
the bottom of the screen. Hide reader governs the reader row
(`#control-pane`), and the Android keyboard work governs a keyboard latch
in the channel view. So this change doesn't touch bar visibility at all.
It puts the bookmark where the reader can actually reach it in each state,
which is what the owner's two suggestions add up to.

- **No read standing:** a bookmark icon in the bottom bar beside the
  hamburger, shown only while a document is open. A press bookmarks the
  first chunk whose start stands on the screen — its top inside the band
  the reader sees, not a chunk that started above the fold and merely
  runs through it. That distinction is the point of the request, so the
  rule is its own pure function rather than the Read button's
  first-meaningful-visible rule, which deliberately accepts a chunk well
  under way. Where no chunk starts on the screen, because one huge chunk
  covers it whole, the bookmark goes before that chunk: it's the chunk
  the reader is in, and refusing would leave the press doing nothing in
  exactly the documents that need bookmarks most.
- **A read standing:** the same press bookmarks just before the highlighted
  chunk, and the read strip offers it in Auto's slot at the row's left,
  since the bar is away on a phone and Auto has nothing to do there. A
  message read keeps Auto exactly as it is, mode, arrows and banner
  included. The reader knows which chunk is lit (`onReadingBlock`'s
  report, the same index the navigator and the light use), so placement
  acts on what the page knows rather than on any estimate of the voice.

A chunk is exactly one block of the one block model (`blocks.ts`), which
the read speaks, the light lights and the navigator ticks. The bookmark
names that index, so the three can't disagree. It draws as the channel's
line does — the accent, solid, the word between two rules, an X at its end
that takes it away — in room the bookmarked block keeps above itself, and
the press holds the block on its pixel through that room arriving (UI rule
R12), rather than pushing the paragraph being read down the screen. That
hold goes through the scroll owner's room, not a plain nudge, so a short
document and either end keep the block put instead of meeting the
browser's clamp. The strip's slot is the read owner's too, since only it
knows a document read pending, painted through a jump, held through a
recovery, or playing.

One bookmark per document, as the channel keeps one per channel, and a
press moves it. It persists in a synced setting of its own beside the
per-document state star and hide use (`docstate.ts`), so phone and desktop
converge with no new API. The separation matters: a tab still running the
page from before bookmarks rewrites the flags' value whole on its next
star, and a key it has never heard of is one it can't erase. Both values
drop their oldest entries until the kept form fits a byte bound, since a
count of five hundred deep repository keys passes the server's limit while
standing satisfied. Beside the index it keeps a
short fingerprint of the block's words, because a document that changed
behind a refresh would otherwise keep the line on whatever paragraph now
holds that number; the line follows its paragraph where the words survive
and keeps the index where they don't, since an edited paragraph is still
the reader's place. A jump-to-bookmark control isn't part of the request
and isn't invented here.

This rides the frontier deployment where the files allow. The frontier
top row and the highlighted-paragraph hold both touch the reader, so
assembly reads their paths rather than assuming a clean replay: in
particular the hold watches the body for mutations, and a bookmark line
arriving mid-read is one of the arrivals it should hold the lit paragraph
through, not fight.

# Acceptance Criteria

- With a document open and no read standing, the bottom bar shows a
  bookmark icon beside the hamburger, and a press places the line before
  the first chunk that starts on the screen — a chunk that started above
  the fold isn't chosen, and one huge chunk covering the screen takes the
  bookmark before itself.
- While a document reads, Auto isn't in the strip and a bookmark button
  stands in its slot; a press places the line just before the highlighted
  chunk, paused or playing. A message read's strip is unchanged.
- The line reads as the channel's blue line in light and dark, its X takes
  it away, a second press moves the one line rather than adding another,
  and the block it stands before doesn't move on the screen when the room
  for it arrives (at most 0.5px, R11 and R12).
- The bookmark survives closing and reopening the document and a reload,
  follows its paragraph where a changed copy moved it, and stays per
  document. Star and hide keep working beside it, including state written
  before bookmarks existed.
- Focused tests and the full page suite run through the farm route, stills
  cover phone and desktop in light and dark, and a cold review reads the
  finished tree. No gate, deploy or waiver is part of this issue.
