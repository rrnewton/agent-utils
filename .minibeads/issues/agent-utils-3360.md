---
title: 'transcripts-shared-controls: the channel controls and jumps over Transcripts agree with what they cover'
status: open
priority: 2
issue_type: bug
assignee: mu-debloat
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-22T13:42:42+00:00
updated_at: 2026-12-22T13:42:42+00:00
---

# Description

[galaxy-preview mu-debloat] The keys came to agree about Transcripts in
#3359 vibe-talk-mode-popup, and the shared controls above it didn't. One
review probe clicked the read-mode control over covered cards and watched
it cycle, and the search toggle opened the bar the chord had just refused,
so the same act answers differently depending on whether a finger or a key
asked for it. That isn't a small inconsistency a reader can learn, because
nothing on screen says which of the two is telling the truth.

Explicit jumps are the other half of the same question, and #3359
vibe-talk-mode-popup's last review found them unowned. Ctrl+Alt+M over
a transcript day passes the screen guard honestly, since its box does
show, but a resolved reference then takes `jumpToGotoRef`'s channel
branch into `jumpFromSpot`, which neither closes Transcripts nor asks
whether the left column is in sight. `rowHolding` reads the hidden
log's children, so `landOnDeepLink` can mark and reveal a row nobody
can see and finish with "Here is the linked message", while a thread
reference changes the place under the day. Pop-out links and Discuss
summary taps share that path, and they aren't the whole class
either: the Draft chip and the Drafts list reach
`jumpToDrawnMessage`, `jumpToThread`, `jumpToChannel` and
`jumpToMessageLink` from a chip standing at Transcripts' foot, with
`draftRow` asking only about `hidden`, and a glossary source tap and
a server search hit's "Show in channel" button call
`jumpToMessageLink` too. So this issue owns `jumpFromSpot` and every
wrapper over it, rather than one chord or three examples. The behaviour predates #3359 vibe-talk-mode-popup. Fixing it
well isn't a guard either, because a jump that closes the view owes
its Back the day it took away; refusing the jump, closing the view
with the day on the jump's stack, and landing beside it in two columns
are genuinely different answers.

The fold items went the other way in the same change, and quietly.
`visibleFolds` asks whether the column being worked on is in sight, so
Collapse all, Expand all and Summarise now hide over the uncovered thread
list and beside Transcripts in two columns. Hiding the fold items is
defensible — they used to act on Main unseen — while Summarise is a global
toggle that would have reached the right thread perfectly well. Nobody
decided that split, and that's really the issue here: which channel
controls the view should offer at all wants its own decision rather than
falling out of whichever guard each control happened to pass through.

# Design

Decide the surface layout by layout before touching a guard: one column
with nothing beside the view, the covered list, and two columns where a
thread or the cards stand in plain sight on the right. A control whose act
changes only what Transcripts covers shouldn't stand there; a control that
reaches a column in sight may well belong, and then its key and its press
have to reach the same column. The read-mode control, the search toggle,
the bookmark and filter chips, Collapse and Expand all, and Summarise are
the set to walk, with the status line included — `b` over the covered list
still announces "No bookmarks in thread view" from the layout refusal, so
"nothing changes" needs to say whether an announcement counts. Decide
the jumps in the same layouts: Go to message by message and by thread
reference, a pop-out link, and a Discuss summary tap, over the index
and over a day, with what Back restores named for each. The channel
picker and Alt+arrows under the cross-channel index belong to that
decision too, rather than being called defects on their own. The
Draft chip and the Drafts list, a glossary source tap and "Show in
channel" are in that same walk, by the wrapper each one reaches.

The number wants resurveying at assembly, as #3359
vibe-talk-mode-popup's does: 3360 was absent from every ref's issue files,
commit bodies and the scratch beside this lane when it was taken, but
other lanes claim numbers where this one can't see them.

# Acceptance Criteria

- In each layout, every channel control standing over Transcripts does
  what its key does from the same column, and a control whose act would
  change only a covered column doesn't stand there at all.
- Page tests press the controls themselves, not only their keys, over the
  covered list and beside a day in two columns, with the whole channel
  state compared as the key tests compare it.
- A jump over Transcripts never says it landed a message nobody can
  see: Go to message, a pop-out link and a Discuss tap each do what the
  decision says over the index and over a day, in one column and two,
  and Back restores what the decision names. The rule is over
  `jumpFromSpot` and its wrappers, not those examples: the Draft chip
  and the Drafts list (`jumpToDrawnMessage`, `jumpToThread`,
  `jumpToChannel`, `jumpToMessageLink`), a glossary source tap and a
  server search hit's "Show in channel" each answer it too. Page
  tests drive each jump itself and compare the place, the mark, the
  status and the history on the return.
