---
title: 'mobile-search-unread-only: search keeps only what''s still unread'
status: closed
priority: 0
issue_type: feature
assignee: wrkbox-ui179
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-29T15:08:22.451693591+00:00
updated_at: 2026-12-29T18:14:09+00:00
closed_at: 2026-12-29T18:14:09+00:00
claimed_at: 2026-12-29T15:08:25.805901230+00:00
claimed_until: 2026-12-31T15:08:25.805763942+00:00
---

# Description

[galaxy-preview wrkbox] Owner UI P0 179, 2026-12-29, in his own words (message 154, 85dfeeaa116f):

> One small picture that we're missing. When I do a search on mobile I get a little bar at the top where I can filter the results on Main or in threads etc. But I don't have a place where I can filter for unread. A lot of the time I want to search for all new updates that mention a word. And I don't care about seeing the already read messages.  Add this toggle to the search filter

## The reading I took, and what it goes beyond

The words ask for a mobile toggle that filters a word search to unread. Three things here go a little past that, and I'd rather name them than let them look like they were asked for.

It stands on a desk too. The bar is one control at every width, and hiding a filter by window would have meant a tablet, a narrowed desk window and two columns each deciding it differently — the same window-guessing that put the X off the screen in the first place. Nothing about "new updates that mention a word" is phone-shaped either; the phone is where the room ran out, not where the want lives.

It also works with nothing typed. That's the bar's existing grammar rather than a new idea: Links, whose messages and Pinned all choose rows on their own, and a toggle that only took effect once you typed would be the one control in the row that appeared to do nothing when pressed. It costs no extra machinery, since the filter pass already runs untyped.

It isn't persistent. Closing the bar turns it off with the rest, and it isn't kept on the device or synced. A saved unread filter is the dangerous shape here, because the list would be quietly missing everything read behind a control that isn't on screen, which is exactly the state #432 read-mode-unify and #1168 read-toggle-two-way spent their effort removing. If the owner wants it to stick, that's a small follow-up with a visible home outside the bar, not something to smuggle in.

## The owner item beside this one

#3508 mobile-thread-list-blank (item 180, the blank space above the words "thread list") lands first in the same series. Over the thread list Unread only stays in the bar instead of hanging under it, so it can't meet that heading however tall the heading ends up, and there's one measured bucket room and one head hold between the two changes. The combined tree re-took the measurements neither lane could take alone: the heading walk with its scrolled legs and the unread walk with its typed list both pass over the merged geometry.


Existing check at 1999c56c1802 found no duplicate lane or issue, and no control that already does this. #259 thread-list-unread-filter gave the cards Unread only, #432 read-mode-unify replaced it with the read mode, and #1168 read-toggle-two-way then retired Hide read, so the bar now offers Show and Fold only and a saved Hide loads as Fold. The open search bar holds dates, whole threads, whose messages, links and labels. None of them asks whether you've dealt with a message, and Fold read steps aside while a search chooses rows, so a phone search for a busy word brings back everything already read with the few messages still waiting buried among them.

The toggle lives in the open search bar over the channel, where a phone already keeps its filters on the bar's second row. On, it keeps only rows that aren't read by the page's one rule (rowIsRead over stillToDo, so a Main root with unread replies stands; threadIsRead's data-thread-read for a card). It works with nothing typed as well as with words, and a message has to pass it along with every other filter in the bar. Closing the bar turns it off with the rest, because a filter left on behind a control that isn't on screen is the state this bar must never be in.

Typed words reach past what's loaded, so the loaded rows can't be the whole answer. The server's search answer carries no read state today, and the page's own dismissal set only covers its window, so a client-only filter would let old read hits stand as if they were unread. Each search scope therefore names which of its hits you've dismissed, and the page judges far cards, quotes and transcript hits with the same stillToDo rule before any of them is counted or placed. Hits from another channel aren't exempt.

# Acceptance Criteria

- The open search bar over the channel shows an Unread only toggle with a 44px target; it isn't shown over the call or Documents, and it doesn't push another control off a 393px phone or overlap one at any captured width.
- With nothing typed, turning it on keeps only unread message rows and unread thread cards, and the count says how many of what's loaded stand. A root whose own messages are read but whose thread holds unread replies stands.
- With words typed, a row or card stands only when it matches and isn't read. It composes with dates, whole threads, whose messages, links, labels and pinned rather than replacing any of them.
- The server's hits obey it too, in this channel and in others: a dismissed far hit gets no card, no seam and no count, and an unread one still stands. An older server that doesn't name dismissals can't prove a far hit unread, so those hits don't stand under the toggle.
- An emptied list says why in the toggle's own words, typed or not, and turning the toggle off, closing the bar, or marking a standing message Done each redraw through the one filter pass with the reader's place kept.
- Focused page tests cover the loaded, card, composition, empty and server-hit cases with negative controls; the full voice_page suite passes; stills show the toggle on at phone and desktop widths in both themes, and the pictures are looked at.
- The version and changelog move with the feature, and Help names the toggle beside the bar's other filters.

# Notes

## Resolution

[galaxy-preview wrkbox] Unread only stands in the open search bar, and the bar now follows the column it's standing in rather than the window. That second half is what a cold review forced, and it's worth saying plainly because it changes the bar at widths nobody asked about.

The review found three layout failures the first walk couldn't see, because it photographed the list scrolled to its foot at three phone widths. Between 401 and 410px the list paid for the bar twice — the hung disc's margin and the two-row head padding, whose exclusion still restated the hang as a 401px window query — so about 100px of blank room stood at the top of every open search there. At 360px a hung disc landed on the "Thread list" title, because nothing reserves a hung line above that heading. And from 481 to 567px the one-line bar ran the X off the screen beside a 26px field, which the old 480px query had left uncovered even before this toggle and this toggle made much worse.

Measuring where the line actually runs out turned up the case a window query can't tell apart at all: in two columns a 1000px desk gives Main 500px, and the X spilled over the thread list's heading. So the page measures the column (`measureSearchRoom`) and names five regimes: two rows under 720px, where the one line returns with a 167px field beside the count against 47px at 600px; Whose hung at 410px or under; Unread only hung beside it at 380px or under; the count out of the visual bar at 340px or under, and Whole threads hung as a third disc at 290px or under, over Main alone. The stylesheet names those regimes and never a width, which is what stops the head room drifting from the hang again. A desk in two columns therefore gets the two-row bar now, and so does a tablet. That's a real change to a screen the owner reads, and it's the honest one: those columns never had room for the line they were drawing.

Two seams are worth naming. A far root you've dismissed whose replies don't match the words doesn't stand, even while those replies are waiting, where a loaded Main root would. The server judges hits, the replies aren't hits, and no scope names a thread's unread state; a reply that does match stands as its own Threads hit. And an active label with a long name can still widen a wide column's Labels button past what the measurement assumed, because that button has never been capped. The put-back seam did close: a read act this page wrote outranks the answer's marks either way, so the Undo beside a far card brings it back without a new search.

What's unverified: no physical phone, no real provider, and no deployed server. The geometry is Chromium at measured widths, the combined thread list included.

A second cold review then typed words where the first walk hadn't, and found the stack under the bar wrong in most of the states that matter. A dragged split was the plainest: two columns can't give Main less than 300px (the split clamps to 30% and the columns only stand at 1000px, so the grid's 260px floor never binds there), but 300px wrapped the X onto a third row anyway, because the count still hid by window width. Docked Discuss beside one column can leave Main 260px, so that column is covered too; below about 240px that grid has crushed Main past anything a search bar can promise, and this doesn't claim it. Typed searches from 481 to 719px guessed two bucket chip rows for every two-row column, recreating #3508 mobile-thread-list-blank's 54px blank, while the long count grew the bar about 12px into the panel. The panel also stood over the hung discs on every typed phone, the Links menu was still priced as the one row of pills it replaced, larger type wrapped the X at 412px because Go to message and the field's basis were still in rem, and the call view paid for a second row it never takes.

The fix prices the whole stack once. Bucket rows are #3508 mobile-thread-list-blank's measured ones, taken where the chips are drawn and whenever the panel resizes; the one guess left covers the unmeasured state, follows the column's regime, and excludes a measured panel outright, so source order can't bring the blank back in a merge. The long count's line is named on the screen and written through a head hold both scrollers share, since the thread list's room stands as padding outside its own scroller and a card's offset from its window can't see the window move. The Links menu names whether its kind chips stand, and the bar's extra height requires Labels, because that's the bar that takes rows. The browser walk now measures typed and untyped legs across the dragged split, 260px, phones, 481, 600, 719 and 720 in Main and over the thread list, Links with its chips, 150% type, scrolled lists whose delayed answer grows the count and wraps the chips, the call view, and a label with Whole threads under the toggle. Its new legs fail on the previous tip, and every leg guards its own premise.

One claim says less than it did. A server answer carries fifty hits chosen before read state is asked about (`DEFAULT_LIMIT`), so "all unread matches" was too strong: an unread hit behind fifty newer read ones arrives only through the server details and More. The search contract itself didn't change. The transient "Unread only" chip can still lie over a seam or a heading for its second and a half, as Whose's does; it takes no press, which the walk now asks about, and the stills wait it out. The scene also says plainly that its scroll to the top doesn't prove a press at the foot of a short listing lands on content, while the walk presses at the foot of the week and asks for a waiting row in the frame.
