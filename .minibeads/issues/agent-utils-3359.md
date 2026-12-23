---
title: 'vibe-talk-mode-popup: the lower-right button opens a checked list of modes instead of cycling'
status: open
priority: 0
issue_type: feature
assignee: mu-debloat
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-22T11:18:54+00:00
updated_at: 2026-12-22T16:07:58+00:00
---

# Description

[galaxy-preview mu-debloat] The owner asked for this at priority 0. The
lower-right button cycles Voice, Channel and Documents today, and the
horizontal tab row it flashes (`#1078 bottom-bar-switcher`) only explains
where the press already took you. That made each press a commitment
before it was a choice, and Transcripts wasn't in the rotation at all
because it lives in the channel's thread picker. The button now opens
a vertical popup above itself, with a check beside the mode you're in,
and nothing changes until you pick a row.

The list is Voice, Channel, Documents and Transcripts, plus Shell
standing disabled on a write-scope page. Shell has no backend yet
(`#2865 vibe-talk-shell-terminal-view` is an approved plan, not a
started one), so the row says it isn't available rather than pretending
to open something. A read-scope page doesn't see the row at all, which
is the standing rule from that plan: a read token never learns a shell
exists. Transcripts joins the top level properly here, since its index
is cross-channel and was only in the thread picker by accident of
where it was built; the picker entry stays, and both ways in keep the
button's word in step.

# Design

The popup is a real menu, not a signpost with a timer. It carries
`role="menu"` and checked `menuitemradio` rows of at least 48px
(UI rule R9, which clears the 44px floor), it opens with the focus on
the current mode, and arrows, Home, End, Enter and Space work the way
a menu's keys should. Escape and the back gesture close the popup
alone, because it's a menu level like the others. A tap outside, a
second press, Tab, or a view chord dismisses it too, and none of those
change the mode. The 600ms settle goes away with the tab row, since a
menu the reader opened shouldn't vanish while they're deciding.

Choosing a mode runs the same entry work the cycle ran, through
`chooseMajorView`. Entering the channel re-reads it, leaving it stops
the poll, and Documents follows its deep link. Transcripts enters the
channel pane first and then opens its view, while every other choice
closes Transcripts, so Channel always means the channel and never the
overlay that happened to be up underneath. Direct Back jumps still use
`showView` and keep their old behaviour.

Chords and deep links keep working, and Ctrl+7 (Cmd+7 on a Mac) joins
them for Transcripts, since Ctrl+6 is reserved for Shell and 8 already
toggles Discuss. The selector dismisses the popup on any chord, ahead
of ordinary dispatch and behind the everywhere chords the window hears
first, so no chord leaves an open list standing over what it did. Existing
channel places and `?v=docs` weren't touched, and I deliberately
didn't invent `?v=transcripts` here: the address still names a channel
place, so a half-wired link would be overwritten by the next sync.
That link wants its own change through visits and places.

Transcripts is a history level over the channel's place as well, because
a top-level mode can't be something Back looks through. The browser's Back
or the place key leaves Transcripts and finds the thread, list or reply it
opened over still there, and forward doesn't walk the channel underneath
it. Escape keeps its deliberate order first — an open menu, then the search,
then the box or picker holding the keys — and only then takes that same
level, in the column holding the keys: while two columns are up, Escape on
the right does that column's Back and leaves Transcripts on the left
standing. An open day is one level more, as each open document is, so Back,
Escape and the place key find the index before they leave the view. Over
the thread list the view covers the cards the way the list covers the
channel, since the list otherwise kept the left column laid out behind it
out of sight and the button named a view nobody could see. That cover
holds for the keys too, through one check that separates the list's
layout from the sight of it: drawing, history and Escape's way back keep
the layout, while the panes, focus, scroll, writing and the cards' own
keys ask whether the reader can see the list. Transcripts therefore has
the channel's box at its foot whether Main channel is on or not, a poll
or reopen on the right doesn't blank that column's thread, closing a day
leaves the keys on the view in sight, and an invisible lit card takes no
Escape. The keys no pane owns ask the same question by column, since
the left arrow went on leaving a hidden thread with its history, Escape
cleared All's invisible thread selection, and the bookmark, fold steps,
read mode, filters and search all acted unseen. An act asks whether the
column it changes is in sight, so the right thread beside the view keeps
its fold, read mode, search and way back, while the left column's
bookmark and filters stay refused from either side and their chips stand
down with them. The pane in use is likewise the one last used while the
view stands: taking the hidden list away from the left pane had let a
live reply light the right column, hand it a focus lost in a day, and
copy from it, and a poll cleared the selection under the view outright.
Opening Transcripts claims the left column, and the focus or a press in
either column claims that one, so a lost focus comes back only where
the reader actually is. A key from nowhere follows that same column,
since Transcripts claiming every body key for itself took PgUp, `h`, the
search chords and Escape away from a right thread the reader had just
been using, and one dispatch judges the layout rather than the screen, so
Ctrl+/ under Settings searches a plain list or a right thread instead of
asking a screen it hasn't returned to yet. Escape does its own column's
work all the way down, too: a lit or linked card beside a day is in plain
sight, and the day's Escape still goes back to the index. Knowing
the column under Settings isn't the layout's to use, though: the key closing Settings
after a resize can be the right column's, so deciding the columns
comes back to the left one first, as choosing a layout always did, and
the jumps of the lists shown are decided again on return. Search
leaves Settings and Help standing over sign-in for the same reason it
refuses covered cards, since closing either screen goes back to
nothing to search, and Go to message and Ctrl+S keep that same guard
rather than closing a screen for a jump or a box that isn't there.
Search also judges a resize behind the screen by the layout the return
will decide, at the width the stylesheet names now, since nothing
decides a layout off the main screen and the layout up is the one the
visit began with. The chord decides all of that before any menu closes,
since a refused press was still putting Recently dismissed's pop-out
down on its way to nothing, and the action menu over Transcripts
standing alone with it. That predicate is the whole one now — the screen
itself, the return behind Settings or Help, the view, and the sight of a
list — because the covering half alone let Welcome and sign-in close the
menus that had survived inside the main screen, and Documents wasn't in it
at all: the stylesheet hides the channel's bar there, so Ctrl+/ lost the
outline to a search nobody could see and a bare / opened the hidden bar.
Go to message asks the same screen question and deliberately not the view
one, since its box shows in Documents. The mode popup is the one menu a
refused chord still loses, and the selector's listener rather than the
search does that, on any Ctrl or Cmd chord. The write chords ask the
same question in their own terms now, since their guard held only the
return behind a covering screen: Ctrl+S and Ctrl+Enter in Settings or
Help over Documents closed the screen and only then found no message
box, Ctrl+Enter changing the screen for a key it still left to the
browser, and a reply among the cards Transcripts covers was the same
case on the channel. The chord decides whether a box waits before it
closes anything, and the covered reply is judged by the layout the
return decides, as the search is — widened, the cards come back beside
Transcripts and the chord writes in their reply. Narrowed beside a day
isn't a refusal either, because leaving two columns puts that reply
away pending, and a pending reply now reopens only on a list in sight
that draws its message: `hidden` alone had counted Main behind the
thread list and the covered cards alike, and preferring the cards
wasn't enough either, because with Main channel off they don't draw a
lone Main message and a fallback reopened the reply in covered Main
just the same. Escape from the empty box at Transcripts' foot closes
the view in the order that gives the reply those cards where they draw
it, and only an empty channel or side box the reply will really
hide lets go of the keys: a reply with nowhere in sight to go doesn't
blur a box still in sight, and Discuss's follow-up isn't a box it
hides at all. Words still holding the keys keep the box — Ctrl+[
from it leaves the reply waiting — while a box the reader already
left doesn't, since the first Escape leaves it for the list and the
second is an ordinary close, the words kept as its draft. Main off
leaves the reply waiting for Main channel or two columns, and the
reply's whole life answers the same way now. Every layout that
settles asks once, so Escape from the Main-off list to a Main
drawing the message gives it back at once rather than leaving it
for a poll, while an explicit mode or non-columns view — Voice,
Documents, Ctrl+1 to Ctrl+3, the picker — puts a waiting reply down
with the docked one, whichever Main setting it waited under. A
thread and two columns keep it waiting through the transition
instead, because `#410 inline-reply-editor` promises the reply again
as soon as its message is drawn: it isn't ready for any list on the
way — leaving the thread list redraws Main in sight before a thread
is shown, and that transient ask docked the reply there for the
thread to put away — and the destination asks once it has drawn,
a narrow Ctrl+4 that never moves the layout and a sent card's Thread
chip included. That hold lives in the destinations themselves rather
than in the picker's press, because a card in either layout, a badge,
the list's own Escape and Ctrl+S through its way back each ran the
same transition unguarded once Pinned stood behind the cards, while
All and Main happened to draw the message and looked clean. Navigation
holds through a whole arrival for the same reason: its preliminary way
back is itself a settled layout, so holding only in the thread or the
columns at the end came too late, and an arrival landing exactly where
that step put it still asks rather than stranding the reply unready.
Leaving a thread asks at once too, where All put back from held rows
used to leave it for a poll. The hold is a counted scope in the reply
session rather than a boolean each destination flips, because an
arrival passes through several of them: the list's preliminary way
back enters two columns, which restore the remembered side thread,
and that thread asked on the way to another thread or the cards,
docking a reply Main doesn't draw where the real destination then
put it away. Only the outermost scope asks, in a finally, and the
callers that span Transcripts' close and their destination — the
picker, the view keys, a sent thread — own that scope together,
since a hold the close took alone is one nothing after it could
release. The right column's X tests whether a reply is docked
besides, as a view change does: a waiting reply still names the
column it was put away from, so the column alone let the X clear one
waiting for a different thread. Transcripts also keeps
the left column's own place now: the view shares `#scroll-area` with
the lists it covers and captured nothing, so a tall day's offset was
simply what a label or Channel in the popup came back at. Opening
captures the left list's anchor and the rows in sight in the list
actually shown — Pinned's included, without widening the place the
layout switches read, which names no rows in the pins rightly — before
anything hides it, and closing restores the anchor deliberately once
the lists are drawn again, before a returning reply or a label's
filter reads where the reader is: a fling still standing in the day
doesn't queue the return behind its momentum. The layout can move
under the day, though, and Ctrl+\\ puts a Main that doesn't draw
All's thread reply on the left, so only a mark naming no row standing
falls through — to the first row that was in sight and the list now
standing also draws, and with no row in common to the offset the
reader left, clamped to that list. A channel chosen under the day
is #3360 transcripts-shared-controls' decision, and neither the old
mark nor its offset belongs in it. The cards and the right column
have scrollers of their own. A Settings label isn't a key
to refuse at all, and it was a search opener the keyboard census
couldn't see — the glass over Transcripts, which #3360
transcripts-shared-controls owns, is another: the callback
showed the main screen and filtered behind whatever view Settings
stood over, Documents' hidden bar included. The reader chose that
label outright, so the press jumps whole — Settings left as its Back
leaves it, the channel brought up through `chooseMajorView` and only
then the filter. That choice enters the channel with its read from
Voice or Documents, and simply closes Transcripts where the channel's
pane already stands: re-entering the pane standing captures no place
and acts on an earlier departure's, so the label (and Channel in the
popup over Transcripts) used to throw a reader part way up a tall
channel to its newest line or to that stale place, while a labels list standing over sign-in stays put, there being no
channel to jump to. The in-app key list and Help's paragraph above it
say all of this in place of "from anywhere", which hadn't been true
of the search since Documents and never was of a box that isn't there.
Ctrl+Enter keeps its own focus exceptions there — another text field and
a link aren't the box Ctrl+S reaches — the search prose names the covered
list and the mode popup a refused chord still loses, and neither
Ctrl+S nor Ctrl+/ promises its browser default away under the full-screen
glossary, where dispatch returns before it swallows anything.
Main's Unread chip belongs to the pass that
redraws its roots' counts for the same reason: the right thread's jump
pass can't decide a chip an empty thread would get wrong, but a reply
marked Done or put back beside Main is exactly what that chip is
offered for, and neither one reached it. Three boundaries
remain follow-ups rather than guesses here. #3362
documents-search-chord owns where Ctrl+/ ought to go in Documents, whose
own search field is the obvious candidate and not an obvious answer;
#3361 off-main-toggles owns Ctrl+8 and Ctrl+g, which still toggle Discuss
and the document outline inside the hidden main screen; and #3360
transcripts-shared-controls owns the third: the shared read-mode and search
controls still stand over Transcripts in every layout, although their
keys now refuse a covered column, while the fold and Summarise items
quietly went the other way and hide over the uncovered list and beside
the view. Explicit jumps belong to that decision too, so the keys
above don't claim them: Go to message over a transcript day can still
land a message underneath the view and say it found it, pop-out links
and Discuss summary taps share that path, and fixing it well isn't a
guard, since the jump's Back would have to restore the day. Which
channel controls and jumps the view should offer at all wants its own
decision. The box at the view's foot also assumes no reply is
open among the covered cards, since an open reply hides both column
boxes and writing there does nothing until the view goes. The button
is one box in every mode on a phone too, with
the bar's spacing paying for the longest word rather than the channel
name, and a short window caps the popup and scrolls it instead of
clipping the top rows.

One trade is accepted knowingly. The old tab row took no pointer events
during a live call, so the way out of sound was never under it; the menu
does take them, and on a 412px phone it covers most of the hang-up and
Talk columns while it stands. The reader opened the menu on purpose, a
tap on the exposed edge still puts it away, and making a menu
tap-through would be worse than the cover. If the owner dislikes it in
use, that's a new issue with a smaller panel in it, not a reason to hold
this one.

The test migration is the bulk of the diff, even though it isn't the
point. Around 250 page and browser tests pressed the switch to cycle,
and each of those presses carried an intent worth keeping exactly.
Two shared helpers now open the popup and choose the next mode in the
old rotation, or choose a named mode where a walk says which one it
wants. Tests that asserted the cycle itself, the tab row, or the
toggle semantics were rewritten to the popup contract instead.

# Acceptance Criteria

- Pressing the lower-right button changes no pane, no mode and no read
  until a row is chosen; the popup stands vertically above the button
  with exactly one checked row.
- Rows are at least 44px tall in a real browser, Transcripts can be
  entered and left through the popup, and dismissal by outside tap,
  second press, Escape, Back and Tab each leave the mode alone. Space on
  a row chooses it, the disabled Shell row still navigates, a short
  window scrolls the panel, and Back over a thread closes the popup and
  then Transcripts before the thread. Back over the thread list finds
  the list still there, an open day goes back to its index first, and
  Escape in the right column of two does that column's Back. Over the
  list, PgUp, Home and End move the day in both Main settings, the cards'
  keys change nothing behind it, and Ctrl+S writes in the box in sight
  with the day and the list both standing; a day closed by Back, Escape
  or the place key leaves the focus on Transcripts, and a side poll or
  reopen keeps `side-log` up. The channel-global keys this issue
  guards change nothing behind the view in one column, over a thread
  or over the list — explicit jumps are #3360's, as above — while
  the right column in two keeps its own; a live reply there lights
  nothing, copies nothing and takes no lost focus, and a poll keeps the
  selection under the view. A key from the body acts in the column used
  last, a heading or a chip claims its column on the focus and on a
  press, Ctrl+/ searches from Settings and Help over a plain list and
  beside a day while refusing covered cards, and Escape in a day leaves
  a lit or linked card beside it alone. A window resized across the
  two-column boundary behind Settings comes back to the layout the
  left column names in both directions — All narrowed, the cards
  widened from the list with a deselected thread held — the jumps
  shown are decided again, and the search chord leaves Settings and
  Help standing over sign-in. That chord judges the resize itself in
  both directions — narrowed beside a day it leaves Settings standing,
  widened from the covered list it searches the cards coming back —
  and Go to message and Ctrl+S leave both screens standing over
  sign-in too, and a refused search chord closes no menu itself while
  still taking the chord — the mode popup goes anyway, because the
  selector dismisses its list on any chord. Welcome and sign-in
  themselves keep the box and popover that survived inside the main
  screen for the search and for Go to message both, whatever view stands
  behind them, and Documents keeps its outline: neither search key opens
  the channel's hidden bar there or in Settings or Help over it, while
  Go to message still opens the box that does show. An empty right
  thread leaves
  Main's Unread chip up, on its scroll and on the Settings return, its
  jump keeps its count rather than naming a draft standing in the left
  column, and a reply marked Done or put back in that thread decides
  Main's chip again in both directions. Ctrl+S and Ctrl+Enter leave
  Settings and Help standing over Documents and over a reply among the
  covered cards, each chord keeping its own default; widened behind
  Settings they write in the reply coming back, and narrowed beside a
  day they write at Transcripts' foot while the reply waits in sight of
  nobody. Escape from that empty foot box gives the reply the cards
  where they draw it, Main channel off leaves it waiting rather than
  behind the list until Main channel or two columns return, and the
  layout button's hand-off waits the same way. A reply with nowhere
  in sight to go doesn't take the keys out of a box in sight, Discuss's
  empty follow-up keeps them either way, words holding the keys keep
  their box while a box already left doesn't, Escape to Main gives a
  waiting reply back at once, and Voice, Documents and Ctrl+1 to
  Ctrl+3 put it down for good with Main on and off alike, no poll
  reviving it. A thread from the picker or a sent card's chip, and
  two columns narrow or wide, keep it waiting through the transition
  and ask in the destination that drew, so its own thread and the
  way back to a list drawing it give it back in either Main setting;
  with Pinned behind the Main-off cards a card's button and its arrow,
  the list's Escape to a thread, All, Main and two columns, Ctrl+S
  through that way back and a place key through it each answer the
  same way, and leaving the thread gives it back at once. A draft
  jump's Back to another side thread and to the cards — the
  remembered thread restored on the way through the list, with a
  thread-only answer waiting in it — keeps the words for the way
  home, and the X closing a different thread does too. A Settings label jumps
  to the filtered channel from the Documents reader, Voice and
  Transcripts over the list — the cards in sight filtered too — with
  an entry read only where the channel actually enters, a tall channel
  already up keeping the reader's place whether they had left it or
  not, and a tall day scrolled in the shared scroller giving the left
  column's anchor back to the label and to Channel in the popup alike
  — mid-fling too, and where Ctrl+\\ under the day left a Main that
  doesn't draw All's reply, the first row both lists show or the
  clamped offset the reader left, Pinned over All included — and it stays in Settings over
  sign-in.
- Shell is disabled with no backend behind it, absent on read scope,
  and Ctrl+0 to Ctrl+5, Ctrl+7, Ctrl+9 and the existing deep links
  still land where they should.
