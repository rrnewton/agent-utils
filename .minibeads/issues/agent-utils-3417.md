---
title: 'docs-channel-filter: Documents keeps the bar''s channel selector, with All first and the channel a switch came from after that'
status: open
priority: 0
issue_type: feature
assignee: mu-frontier
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-24T00:42:00+00:00
updated_at: 2026-12-24T00:42:00+00:00
---

# Description

[galaxy-preview mu-frontier] Owner UI request at priority 0 (chat 159,
first of two lanes; #3418 is the second), as the coordinating team
relayed it: Documents is global today, and it should have the same
channel selector as the Channel view, with an All mode that's the
default on the first visit. Switching from Channel to Documents should
stay in the same channel, with the control stable. The voice agent's
scope and default don't change now. The lane didn't receive the owner's
verbatim words, so this issue doesn't invent a quotation for them.

Two clauses meet on the very first Channel-to-Documents switch, and the
lane resolved them in favour of the stated default: the first visit is
All however the reader arrives, because that's the global list
Documents always showed, and every later switch from the channel stays
in that channel. A reader who wants the channel on the first visit has
it one choice away in the selector standing right there.

# Design

- One selector, literally. `#discord-channel` keeps its place in
  `#bar-pack` in both views rather than gaining a twin, so its box, its
  channel order, its service groups and its keys are the same by
  construction. Over Documents it gains an All choice at its head and
  shows the Documents scope; every other view gets the channel picker
  back exactly as it stood, words included, because a channel view
  reads one channel and never offers All. A channel-list redraw under
  Documents points the control back at the scope, so a rename or a
  client-config landing can't quietly show the channel being read.
- The scope isn't the channel being read. Choosing a channel in
  Documents moves neither the Channel view nor the voice call, which
  still hears every watched channel and still shows no selector. Only
  a mode switch from the channel — Transcripts standing in its pane
  included — adopts that channel, and only after the first visit. The
  call, a deep link and a Back returning to the list keep the scope
  last chosen, since the list a Back returns to is the one the reader
  left. The choice is kept on the device beside the active channel,
  not in synced settings.
- The scope goes to the server on every list read, which is what makes
  paging and the total the channel's own; a client-side filter over
  the global newest page would miss a quiet channel's documents
  entirely. A scoped row carries that channel's mentions, count and
  times, so a document linked recently elsewhere doesn't sort as this
  channel's newest, and React in this view answers a mention here.
  Full-text search takes the same scope, while the glossary's evidence
  stays global. The type chips, Downloaded, Starred, hidden documents
  and the name filter compose with the scope as they did with the
  global list, and the Fetch menu's visible and since actions act on
  what the scope shows.
- A scope change starts the list at its newest end, as a channel
  change does, because the recorded place names another channel's
  cards. An open document keeps its place and the list behind it owes
  that landing at Back. The reader stands the selector down with the
  chips and the Downloaded/Starred pair, since all of them filter a
  list that isn't on screen. Reads still in flight for the old channel
  paint nothing into the new one, and a scope whose channel leaves the
  picker falls back to All rather than filtering invisibly.
- Phone room is the one trade. The Documents row has about 29px of pack
  at 375px while Fetch stands in it, and the selector needs 80px at
  its floor, so no arrangement keeps every old placement and a stable
  selector. Fetch takes the filter row's right end on a phone, still
  visible and one tap away, and the chips reserve its measured width, busy labels
  included, so a counted run shrinks their scroller instead of covering
  it. That choice is what makes the box exact: Downloaded plus Starred
  cost what Channel's thread icon plus Discuss cost, gaps included, so
  the selector lands at the same left edge and width in both views at
  the priced phone widths, in the dock and in the header alike — the
  header pays the dock's tighter edge while the bar stands there. At
  360px both views draw the selector's floor and the pack scrolls, so
  the equality doesn't promise that width a fit. The pair the owner
  placed in #2001 doesn't move. A desk keeps Fetch in the bar, though
  the selector standing in the pack still moves what sits beside it,
  and a coarse-pointer tablet takes the phone trade even where the row
  had room. Fetch's menu and its since prompt open above the row Fetch
  now stands in, in either bar placement.

# Acceptance Criteria

- Page tests cover the first visit on All, a choice scoping the list
  on the server, Channel to Documents staying in the channel after
  that, All never appearing in the channel view, the call changing
  nothing, the selector's keys stepping through All, a reload keeping
  the scope, and the phone bar fitting at 375, 393 and 412px priced
  from the phone's own rules.
- Unit tests cover every list read carrying the scope, the held window
  never merging across channels, a late page painting nothing, search
  dropping the old hits and searching the new channel, and the scope's
  grouped picker, words and vanished-channel fallback. Rust tests
  cover scoped order, counts, paging, totals and search beside the
  unscoped list.
- A real-server browser walk measures the selector's box in Channel
  and in Documents at 375px and holds it to half a pixel, with no
  sideways scroll and every other control whole in the viewport. Stills
  at 375 and 1280, light and dark, cover Channel, Documents on All,
  Documents on one channel and Fetch's menu open, with BUILD.txt.
- Cold review before the farm, the farm held until READY lands at the
  exact tip, and a custody draft meanwhile. No gate, deploy or waiver
  claim comes from farm evidence.

# Notes

Assigned by wrkbox as #3417 docs-channel-filter over 63310b79, in a
nested worktree of the existing vtpage slot. #3418 hide-channel works
the same picker from the other side — hidden channels out of it, with
a Hidden submenu — so whoever assembles the two should expect the
picker's options and the fit arithmetic to need a look together. The
scope already falls back to All when its channel leaves the picker,
which is the behaviour a hidden scoped channel wants unless #3418's
submenu makes it reachable again.

The cold review's successor closes the two scope races it found — a
page started just after a scope change, and an overlapping refresh
clobbering the fresh landing — gives the header placement the dock's
edge with a priced case, and reserves Fetch's busy width by measure. A
document link no longer spends the first visit, since the reader hides
the selector it would have met.

The delta review then drove the races a round further, and its successor
serializes the list's refreshes rather than letting a landing and a
document-event batch supersede each other without either painting. Bare
asks coalesce into the re-read owed behind the one standing, a superseded
read that throws reports nothing, and a failed landing gives its place to
that re-read instead of leaving the new channel at the old offset. Every
showing of the list also re-measures Fetch, with a watcher on the button
for a window crossing regimes, since a run that counted in Channel left
the reserve of the label the reader had left.

Two limits are worth stating. A document's reader still shows every
channel's mentions once it's open by link, because the document is the
subject there rather than the list. And the page fit test's other views
still price the base rules rather than the phone's spacing, which this
lane fixed for Documents alone; the browser walk is what proves the
real fit.

Assembly with #3418 hide-channel settles the picker the other way from
the early note above, because the submenu does make a hidden scope
reachable. The directory owns the channel facts and every option, while
the view on screen owns the subject: the Documents scope there, and the
channel being read anywhere else. Scope validity comes from the server's
channel list, never the level currently drawn, so browsing Hidden can't
widen a visible scope and only a removed channel sends Documents back
to All. All stands first at either level and includes hidden channels'
documents. A hidden channel picked from the submenu scopes the list,
leaving and Escape settle on that scope, another device's hide moves no
list, and Alt+arrows walk All plus the shown channels, leaving a hidden
scope for All going down or the last shown channel going up. iOS still
hasn't been checked: whether its wheel leaves the standing hidden option
out, and whether it reopens the submenu from code, remain unverified,
and no farm result should be read as claiming either.
