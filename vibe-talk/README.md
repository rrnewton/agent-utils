# vibe-talk

A small Rust web server for reading, discussing, and replying to your coding agents' chat messages
from a phone. It supports Discord directly and other services, including Google Chat, through a
compatible HTTP bridge. Messages can be read with the phone's speech engine or ElevenLabs;
voice conversations use ElevenLabs by default or a deployment-managed WebSocket provider.

It is a **bridge, not an agent host**. It holds the chat backend's credential, answers questions about
channels over an authenticated HTTP API, and serves a phone web app at `/`. It is deliberately **not**
co-located with the coding agents: it needs no access to any development workspace, and nothing in
it is tied to the machine it currently runs on. It starts in Podman on a laptop and is expected to
move to a small cloud host unchanged.

The design decision behind it, stated plainly: composing hosted products would also work (see
[`RELATED_WORK.md`](RELATED_WORK.md), which recommended exactly that), but a server is
needed either way to hold the chat credential, and this project would rather own that front
door than hand it to a vendor.

## What it does in v0

**Pull by default, with optional adapter push.** Reads and replies use the configured chat HTTP
API. A deployment may separately give an external provider adapter a dedicated ingestion token;
that adapter pushes normalized events into vibe-talk so an open page can update immediately. The
adapter endpoint is authenticated but does not itself make the deployment public or verify a
provider signature, so any external subscription receiver remains the adapter's responsibility.

**Both summary and full text.** Speech cannot be skimmed, so a digest exists — one short line per
message. But the capability that actually matters is **semantic random access**: describe a message
in your own words ("the one about the mac runner") and get *that* message back **in full**. That is
`POST /api/v1/channels/{id}/resolve`, and it is the reason this exists rather than a
text-to-speech bot.

**Messages and threads.** The channel view opens in **All** where the channel's chat service has
threads, and in **Main** — then the whole channel — where it has none, until you choose another
view. The choice belongs to that channel: another channel opens in its own choice or its default,
and coming back opens this one where you chose, across a reload too (see
[Reopening where you left off](#reopening-where-you-left-off)). When the backend finds threads,
four views are offered, in the view picker and on Ctrl+1 to Ctrl+4 (Cmd on a Mac), and the call's view on Ctrl+0:

* **Main** shows channel messages, with a reply-count button below each thread root.
* **All** interleaves channel and thread messages chronologically. Colored **Thread** badges
  distinguish conversations; tapping a badge opens that thread. Every message of an answered thread
  also has a strip in the thread's colour down its left edge: a click on it (or `t` on the selected
  message) selects that thread without leaving All, dimming every other message; the same strip,
  `t` again or Esc lets go. Read state still shows: the thread's own archived messages stay dimmed,
  and a dimmed unread message outside the thread keeps its colour, while read ones go grey. While a thread
  is selected, a mark among the floating chips says which ("Thread" on a phone), and its × lets go.
* **Thread list** is a card per thread — its name and summary, or its first message, and its reply
  counts — ordered by most recent activity at the bottom, across the window. Opening the list starts
  at that end; **Older threads…** above the oldest card reads further back. Esc goes back to the view
  it was chosen from. A thread opened from a card opens across the window, the card moving up to
  head it; every thread opened across the window, however it was opened, is headed by its card, and
  the card's × (or Esc, or ←) goes back to where it was opened from. **Unpack** in its heading
  (key `u`, kept on this device) goes between **Pack all** and **Unpack msgs**, saying
  which (`#440 thread-card-pack-toggle`, one toggle since `#2691`): an unpacked thread draws its messages under its card, in time
  order on a bridge in the thread's colour, as **N replies** gathers one thread in **All**. While unpacked,
  **All** stands every message open, or **Last K** only the last K in its field (3 until you say otherwise),
  the older messages folded behind one centred line — **N folded messages, M unread** — whose **First 5**
  and **Last 5** peel five more open at a time. Each
  card also packs and unpacks its own thread: a click on it (or Enter or `o`) goes three lines → the
  card whole → whole with its messages unpacked → three lines, a card that says a summary going two
  ways; the ▲ in the first unpacked message's gutter (where All's bridge has its ×), or `^`, packs the
  thread with its card kept where it is. However it is packed or unpacked, the card stays exactly where it
  is on the screen, even at the foot of the list (`#459 pack-keeps-card-still`): the list then scrolls
  past its end, leaving blank room where the messages were, which gives way as you scroll up (scrolling
  down never goes back into it) and as new messages fill it; Unpack does the same for the selected card.
  The gap a packed thread leaves holds for a moment and what is below slides up into it; unpacked, what
  is below slides down (`#460 pack-gap-slide`; nothing moves under the system's reduced motion). A
  thread's own choice outranks Unpack until Unpack is pressed again, and both are kept on this device. The Threads view highlights no card and dims none, as All
  and two columns do (`#277`); a click there is the pack toggle. The read
  modes apply inside each thread, a collapsed run of read messages hanging off its bridge. The
  unpacked messages are message rows like any other: the mouse lights them, ↓/↑ and j/k walk cards
  and messages in reading order, every key about one message acts on the one selected, ; and : open
  and fold them, and → goes into its thread (`#407 unpack-row-parity`). A thread
  whose replies are not held yet is read as its card nears the screen, its newest page only.
  **Main channel** beside them (key `a`, kept on this device, `#419 threads-view-main-messages`) adds the
  main channel's messages that are not threads yet, as message rows among the cards in the order they
  were posted, and makes the main channel's message box the last card at the foot. **Thread** or
  **Reply** on one of those opens the reply under it in the list (`#410 inline-reply-editor`), starting
  its thread where the service starts one on a reply, rather than opening the thread view; the box at the
  foot is hidden while a reply is open and comes back when it goes. The chips sit on the row of the
  search glass, the cards starting under it. A message you send is among those rows at once, under Hide
  read too (your own messages count as read there), and a send still on its way, or one that failed, shows
  its receipt over the box at the foot (`#430 threads-main-own-sent`): every list keeps what you sent from
  the page in sight for as long as the page is open.
  The last chip says the order of the cards, **Latest update** (each where its thread last moved, as
  always) or **Thread created** (each where its thread was started); a press, or key `d`, goes to the next
  order, kept on this device, the selected card staying in view (`#426 threads-sort-toggle`). Main channel's
  messages stand among the cards by when they were posted in either order. The orders are a table, so a
  third would make the chip a menu.
  Your own messages among them stand centred in the column, as wide as your messages always are, so they
  do not read as the last reply of the thread above (`#424 threads-main-own-center`); the agent's, and
  yours in every other list, are where they always were.
  Wherever a card says a summary rather than the thread's first message — here and at the head of an
  open thread — that first message stands first under the card as its child, however read it is; a
  card that already is the first message gains no second copy (`#404 threads-unpack-all`,
  `#405 root-under-summary`).
  No card shows more than **Thread card lines** of its first message (`#522 thread-card-max-lines`; 5
  until you say otherwise, 1 to 12, in Settings under Messages and kept on the server). A line is
  counted as a phone's card wraps it — word by word at 36 characters, measured in Chromium at 393x852 —
  by the server and the page alike, so a wider card shows the same words in fewer lines. A first
  message longer than that is summarised from its first reply, where a short one waits for a third
  message (`#484 summary-card-threshold`), and goes under its card as above. A card shows the first
  message as its row does, lists, line breaks, code and links, and stops only between lines, never
  inside a line, a list item, a code block or a quote (`#528 thread-card-markdown-and-cap`). While a
  summary is being written (the server says it names threads) the card shows those first lines and the
  message is already under it whole, so only the card's words change when the summary arrives; the
  thread list is read again within seconds meanwhile. A summary already written comes with the page: a
  thread's root carries its name and sentence on every read, and on the device's saved copy. Without a
  summary (summaries off, or none a minute after the thread last moved) it is split: the card shows its
  first lines and **…**, and unpacked, the rest is the first row under the card, starting **…**,
  formatted, a numbered list going on with its numbers: the first message's own row, its author and
  time, with no buttons of its own, so a reply, a reaction or Done from it is the first message's. A
  first paragraph longer than the card on its own is not split: the card shows its first lines, clamped,
  and the whole message is under it. A table, a code block or a quote is never cut or clamped: one too
  tall for the card at the head of the message is one line there, "Table (7 columns × 6 rows) …" or its
  first line and **…**, and is drawn whole, as itself, in the row under the card. A link to the first message, opened over these cards, lands on
  its card.
* **Two columns**, on a desk at least 1000px wide, put Main on the left and the same thread list on
  the right, where a thread chosen from it opens under its own card, moved up to the top of the column,
  still in its colour and still joined by its line to the thread's first message on the left; the
  card's × goes back to the list.

A source added through Settings is always a separate entry in the channel picker, even when that
source identifies one upstream conversation rather than a whole room. The thread list is a
different projection: it lists child conversations within the currently selected channel, and is
absent when the configured backend does not provide thread timelines or when the selected channel
is itself one conversation. It is not an alternate picker for added sources.

The selected channel or space is remembered when you reopen the app. Each window remembers its
own, so a reload brings a window back to the channel it was showing even when another window has
since chosen a different one; a new window opens on the channel chosen last in any window. If it
is no longer configured, the app selects the first available channel.

Tap a root's reply count or a thread-list entry to open its history. **Back**, or a swipe right,
returns to the view and scroll position you came from. The selected thread has its own history,
draft, and posting destination. Reply counts marked approximate come from the provider's estimate.
A thread nobody has answered yet — Google Chat and Slack name one for every message — is not a thread yet:
its tag is a plain grey **Thread**, drawn like **Reply** beside it with no thread colour, it gets no
reply-count button, and it is not offered in the picker. Tapping it **starts the thread**: the thread
opens with only that message in it (on the right, in two columns) and its message box focused, and
the first reply you send from there is posted into the message's thread. The first reply — yours,
or anyone's arriving on a read or the live stream — turns the tag into the thread's coloured
**Thread(1)** without a reload. A thread can only be started where the chat service has named one for
the message: every message on Google Chat and on Slack (whose thread is the message's own `ts`; see
[Slack](#slack)), a Discord thread somebody made that nobody has written in yet. Discord threads are
created in Discord, so a Discord message heading none has no tag. On a read-only channel the grey tag
is not shown, since nothing could be posted to start the thread.

**The back gesture stays in the app** (`#304 back-gesture-in-app`). The phone's back gesture — in the
installed Android app above all — and the browser's Back, or a mouse's back button, close what is open
over the channel, one thing per press, exactly as its own **Back**, **X** or Esc closes it, with the
focus and your place in the list coming back as they do there:

* a thread, in one column, opened from the thread list (the gesture goes back to the list), or on the
  right in two columns;
* the thread list, back to the view it was chosen from — a thread, if it was chosen over one;
* a reply open in a list, its words kept as a draft;
* Settings, and Help, back to Settings or to wherever **?** was pressed;
* a message's **⋯** menu, the reading-pace popover and the prompts tray, before whatever is under
  them — a thread under a menu stays open until the next press.

With nothing open the gesture leaves the app, as it always did. Main, All and two columns are views,
not screens, so choosing among them (the picker, Ctrl+1, Ctrl+2, Ctrl+4) adds nothing to go back
through; the thread list is one thing more. The call's view, the search, a message's details sheet,
a highlighted card and the agent's proposal to post are not screens either, and the gesture never
answers a proposal. The page keeps one browser history entry for each thing open, all at the page's
own address, `/` — the URL never changes, so a reload opens the app just as before. The
on-screen ways out still close at once, and then go back through their entry with `history.back()`,
so the next gesture never lands on a stale one. A menu has an entry too, in every browser, rather
than a close watcher: Chrome's close watchers hear Esc and the phone's gesture, but not the
browser's Back on a desk, a mouse's back button or Alt+Left.

A reload keeps the tab's history, and the page stands on the entries the earlier load left rather
than leaving them under it. What it reopens as it loads, from the channel this device saved (see
[Reopening where you left off](#reopening-where-you-left-off)), takes them over: reloaded in a thread
opened from the thread list, the first Back closes the thread and the next the list, whether or not
you have touched the page yet. Where it reopens less than there were entries — Settings, say, is
not reopened — it goes back through the rest at once. So no stale entry is ever left under the page:
in the installed app, whose history starts at the app, the Back after the last thing closes is the
system's, as it should be, and no press is spent on an entry left from before the reload. Anything
with no entry to stand on — more than there were entries, or what is reopened only once sign-in
answers, where the device had saved no channel — gets its entry at your first touch, because
Chromium's back button skips an entry a page pushed before it was touched.
`make -C vibe-talk back-gesture-browser` walks this in a real Chromium at an Android phone's size,
with the app as the tab's first entry, and at a desk in two columns.

**Reply answers a message where it is.** Replying to a thread message posts in that thread, from
any view, including **All**. Replying to a main-channel message posts in the main channel as a reply
to it: a quote on Google Chat, a reply link on Discord. (Slack has neither, so its backend posts
such a reply in the message's thread; see [Slack](#slack).) Where the chat service has already named
an empty thread for the message, as Google Chat does, the reply's box also offers **Start a new
thread from this message**, unticked each time it opens; ticked, the reply is posted into that
message's thread as its first reply, the way the grey **Thread** starts one. It is offered exactly
where that message's tag is the grey **Thread**: once the page holds a reply in the thread, from a
read or the live stream, the tag is **Thread(1)** and Reply has no new thread to offer. That holds
while the reply is open, too: a reply that arrives in the thread takes the box away. An unticked
reply then still goes to the main channel; a ticked one still goes into the message's thread, now as
a reply in it, and the note under the box says so. A draft put down with the box ticked has it ticked again when you come back to the same message,
until the page is reloaded; if the thread has been answered meanwhile, the draft is still bound for
that thread, and says so, rather than going to the main channel. After **Send** you are where you
pressed Reply, and the message's tag is already its thread's **Thread(1)**. Slack does not get
that box: its reply already starts the message's thread, which the server says with
`replies_in_thread` in `/api/v1/client-config`. Nor does a Discord message that heads no thread:
Discord's threads are channels of their own, which vibe-talk does not create. A Discord message that
heads a thread somebody made in Discord, with nobody's reply in it yet, does get the box, as it gets
the grey **Thread**. The other way out of a thread is **Post to main** (`#1052 post-to-main`): where a
reply would join a thread, the reply's box — in the stream and the floating quick reply alike —
offers it left of Send, unticked every time either opens and never kept with a draft. Ticked, Send
posts a new top-level message in the main channel answering this one, so one point of a status
thread becomes its own clean discussion whose root still carries the blue reply arrow back across
threads; nothing is posted in the old thread. A message that arrived on the live stream
without saying which thread it is in, and that no read has placed since, is placed by one read of
**All** before the reply is posted; if that read fails, nothing is posted and the reply keeps its
text for **Retry**. Until it is placed, whatever you send next in that channel waits for it. A
message the live stream says was removed is still drawn until the read behind the removal lands, but
a reply to it goes nowhere (`#315 removed-reply-target`): the reply's box says the message was
removed, and **Send** posts nothing and keeps your words. A reply already waiting to be placed when
the removal comes is not posted either, and says why. That holds through a reload before the read
lands, as during an outage.

**A reply marks read what it answers, whichever way it was started.** `#256 reply-marks-read`,
`#300 reply-marks-read`. Reply on a message and opening its thread to write in it both make a reply
to the message before, so they mark alike:

* **A targeted reply** — **Reply**, **Quote reply** or a row's **Draft**, open in the list — marks
  the message it answers, on Main or inside a thread, and only that message, never the rest of its
  thread.
* **The first reply that starts a thread** marks the thread's first message, however it was started:
  **Reply** on that message (with **Start a new thread from this message** ticked, or on Slack, where a
  reply is a thread reply), or the thread opened from its grey **Thread** (or **→** on the message)
  and written in while nobody had answered it.
* **A later message written in a thread's box** marks nothing, and nor does the main channel's box.

With **Hide read** on, the first reply typed in a new thread's box marks the thread's first message
read, so the thread view empties, the same as pressing **Done** on that message.

Marking read is what the message's own read action does. Once the chat service has taken the
reply, the message is marked Done exactly as its **Done** button would mark it: on the server, at
once on screen in both columns, with the **Undo** chip to take it back, and with the bookmark line
sliding on if it was right above that message. Its button then reads **Unarchive**, **Hide read**
leaves it out, **Fold read** folds it, and a thread's count of unread replies on Main stops
counting it. Where the chat service lets vibe-talk move its own read marker — where the **⋯** menu
offers **In** *the service* **only** — that marker is then moved through the message as well, as
that item moves it: for the whole space, and never backward. It is moved only once that Done is
saved: a message already drawn Done by a Done still on its way to the server (**Done**, **e** or a
swipe just before the send went) waits for it, and is not marked in the service at all if that Done
fails or is put back meanwhile, since the service's marker cannot be moved back (`#311
sent-read-waits-for-done`). So it is with the reply's own Done: **Undo** pressed while that is being
saved asks the service nothing, unless the server refuses the Undo (`#327 done-races-remaining`). A
message whose Done was saved before the send went — here, on another device, or before a reload, even
one **Hide read** has already left out — is marked in the service at once. The server does not ask the
service again for a message it has already marked through, by a reply or by that item, nor for one
before it, and the service's bridge keeps its own cursor forward too. The status line then says
**Marked read here and in** *the service*. Slack has no such marker for vibe-talk to move (its **Clear
unread in Slack** setting is separate and unchanged), and nor does a bot on Discord itself.

**A reply never moves the service's marker past what vibe-talk holds of the channel.** On a channel
that is one thread of a larger space — a registration narrowed to one conversation — the service's
marker still covers the whole space, so moving it through a reply's message would mark every earlier
message of the space read in the service's own app, messages vibe-talk never received, and nothing
here could move it back. There a reply marks its message Done and nothing more, and so does a reply
in a channel whose service cannot say what its marker covers. **Mark read in** under the **⋯** menu
still moves it when you choose to, labelled with the whole space. Such a reply's status line says
**Marked read here, not in** *the service*, and why; a channel the page already holds as one thread
asks nothing at all, and the Done's own words say the service was not marked.

Opening Reply marks nothing, and nor does a send that fails or is only partly posted; the **Retry**
that sends it does. A message already Done is left as it is, and the **Undo** chip keeps offering
the last Done. A reply that finishes sending after you have moved to another channel marks its
message Done on the server only, with no **Undo** here, and moves the service's marker where it can.
`make -C vibe-talk reply-marks-read-browser` walks it in Chromium at 1280x800 in two columns: a Reply
docked in each column, a later message in an answered thread's box marking nothing, and the first
reply typed in a new thread on the right marking its root read in both columns. `make -C vibe-talk
done-sync-browser` holds each Done on the server while a Reply is sent, and checks the service is
asked nothing until the Done is saved, and nothing once it is refused.

**A voice agent's reply follows the same rule.** Its `post_reply` with a reply target is a targeted
reply; it has no thread box of its own to write in. Once it is posted — at once, with **Ask me
before the voice agent sends** off, or when you confirm its card by a tap or a yes — the server marks
the message it answers Done and moves the service's marker through it where it can, never backward,
never twice, and never on a channel whose marker covers more than the channel (above). The page
shows that Done at its next read of the channel. A proposal not yet confirmed, a refusal and a
partly posted reply mark nothing.

**The reply says where it goes, and the list shows what came before.** The note under the reply's box
names where it posts when that is not the plain answer in place: into the message's thread, into a new
thread, or, while the stream has not said where a message is, that the thread is not known yet. The
message itself stays the row it was, everything before it above it, and its replies are gathered under
it (`#410 inline-reply-editor`, below).

**A reply points at what it answers.** A message that is a reply is set in from the left, with an
arrow beside its box. When the message it answers is the one directly above it, the arrow leaves
the top of the box's left side and reaches up until it touches that message; when the message is
anywhere else, the arrow leaves the middle of the left side and slants away up to the left. Tap the
arrow to go to the message it answers, which is brought to the top of the list and lit for a
moment: in the view on screen when it is shown there, and otherwise in **All**, which the channel is
then kept in as if you had picked it. A message not loaded yet is looked for a few older pages back,
with progress in the status line; one further back than that, or no longer in the channel's history,
is said so there. While the reply is off screen, **Back to reply** returns to it.

**A message says how many replies it has.** Its **Reply** reads **Reply (1)**, **Reply (2)** once
replies to it are loaded, in any view, yours included from the moment you press Send, so an answered
message says so on the button that would answer it again; a screen reader hears "Reply, 2 replies
already". Replies that point at no message, such as a thread's, are counted by **Thread(N)** and
**N replies** instead, so on Slack, whose only reply is a thread reply, Reply stays **Reply**. When a
reply is not the message directly below, the message it answers has a small blue circle on its
lower-left corner, the other end of that reply's arrow. Tap it to go to the reply, brought to the top
of the list and lit as an arrow's tap brings what it answers, in **All** when the reply is in another
part of the channel. With several replies, each tap goes on to the next in time order, starting with
the first that is not directly below. The circle is not drawn for a reply directly below, whose arrow
already meets the message, nor in a gathered conversation, nor in the Pinned list.

**A message's replies can be gathered under it.** **N replies** under a message moves its loaded
replies, and the replies to those, all the way down, in time order, to sit directly beneath it in
**All**, joined to it by one line, while everything else stays where it was and the message stays
where it was on the screen. Tapping a reply's arrow twice does the same for the whole conversation
the reply is in, under the first message of it that is loaded; one tap still goes to the message
it answers. Nothing is read or archived by it. The **×** beside the line, or the pressed **N
replies**, puts them back in time order, as changing view or channel, or filtering from the search
bar, does. **Thread(N)** opens a message's thread.

**On Main, a message whose thread holds unread replies says how many.** Beside its **N replies**, a
chip in the accent says **M unread**, and a tap on it opens the thread at the first of them. Unread is
what the read modes call unread: not Done, not your own words, not a placeholder read automatically.
Such a message stays in the list under **Hide read**, and is never folded into a run under **Fold
read**, although it is still drawn as read itself. The count follows replies as they arrive, as they
are marked Done here or on another device — Main's own refresh says which, with no read of All or
the thread — and as you answer in the thread, your own words counting as read and the reply you
answered marked Done. It counts the replies
the page holds — from **All**, from threads you have opened, and from the live stream — with their
Done state. While you stay on Main only Main is read, and the live stream brings a reply only once a
poll has found it (on Slack, only in a thread rooted on the newest page of the conversation's
history: see [Live thread replies](#live-thread-replies)), so an answer can exist before the page
has it: Main's refresh still reports each message's
reply count, and replies counted there that the page has not brought, posted since it last read the
thread or All, count as possibly unread. The chip then says **M+ unread** beside what is known, or **N
new** when nothing the page holds is unread, and the message is kept under both read modes until a
read of the thread or of All brings those replies. A tap reads the thread: it is drawn at once from
what the page holds — the rows of an earlier visit, or the copy saved on the device — and the read
behind them brings the reply and lands on it. Replies older than anything read of the thread are not
counted either way: **M+ unread** means older ones may not be loaded yet, and a thread with none it
knows of unread or new says nothing. Discord's own threads give only an estimated count, so there
nothing is inferred from it. `#222 unread-replies`.

**All is read behind Main when Main's counts call for it.** When a refresh of Main finds messages
whose reply counts are ahead of the replies the page holds — always so when Main is opened cold, on a
device that never read All, where every message with replies would otherwise say **N new** until All
happened to be opened — the page reads All's newest page once, behind Main: no loading line, nothing
waits on it, and a view switch is drawn from what is held as ever. The counts are then exact for
every thread All brings the replies of — on Google Chat all of them, on Slack at most ten (below). It
is not free: on Slack one read of All is a few of the chat service's calls for the channel's history,
plus one for each thread with new replies since the server last read it (a thread it has not read
in fifteen minutes is read in full); on Google Chat it is one more page. So it happens
at most once every five minutes per channel, counted from the last read of All of any kind, including
one saved on the device; only for news — a message already seen at the same count by the last such
read does not ask again; and never while the page is hidden. A read that fails waits out the same
five minutes. Discord's own threads never ask, having no exact counts. On a Slack channel where agents
keep answering while you sit on Main, that is a read about every five minutes: some 130 of Slack's
calls an hour on top of Main's own refresh. Behind a slow chat service that read can land after
Main's own reads have moved on, so it changes only what the page holds from before it was sent
(`#316 late-counts-resurrect`): it never brings back a message removed upstream since, nor puts back
the text from before an edit a later read of Main has brought, nor takes away a message that arrived
while it was out. It still brings the replies the page did not hold, which is what the counts need,
but not one that a read of its thread sent after it no longer found: that reply was removed upstream,
and would stay in the thread until the next full read.

**Slack's All brings the replies of every thread on its page** (`#603 server-side-search`). Slack's
history lists top-level messages only, and each thread's replies cost a read of their own, so a
thread the server's message cache already holds whole (exactly as many replies as its root counts,
ending on the latest reply the root names, listed by reads in the last two hours) is taken from the
cache at no call, for a write-scope caller with serving on, and every other thread is read upstream:
its newest 50 replies. A notice counts the threads longer than that. (Until `#603` All read the
replies of at most ten threads per page, the ten most recently active, and a server from before it
still does.) `#611 timeline-read-failures`: one All read reads at most ten threads that cost a call
(`FLAT_UPSTREAM_THREADS`), the most recently active first; a thread whose root says what it said at
its last full read costs none, so the threads past the ten are read by the next All reads, and a
page of twenty-five threads has every thread's replies after three. A thread whose replies cannot
be read is left out of the page instead of failing it, and after a rate limit the read asks for no
further thread. Either way the notice counts the threads not read just now, in the words the page
reads as "not every reply is here", so nothing it holds is taken for deleted. The thread list's scan
of a conversation's newest history (up to ten requests) answers the list's steps back ("Older
threads…") for a minute (`THREAD_SCAN_KEEP`); a newest list always scans again, since the page takes
its summaries as they come, and a post from this server forgets the scan. A thread whose replies a page leaves out is on the page with its count but not all of
its replies, which says nothing about them: the replies the page already holds for it
stay held, counted and drawn, and its count says **N new** for any it has never held — on a device
that never read it, such as a fresh one, that is every reply it has. Nothing brings those replies
while nothing new happens in the thread; opening it reads it (it is never drawn from All with its
replies missing), and marking the message itself Done on Main — its own **Done**, or **Mark read
through here** — says you have dealt with it: replies no read has placed are then taken as read, and
only a reply posted after that counts as new. **Undo**, or putting the message back, takes that back.
Done in All, in a thread or in the Pinned list, where nothing says the message has new replies,
settles none. Neither Main's refresh nor a step back in All bringing the message alone counts its
replies as old; a step back that brings, without its replies, an old thread All's newest page did
not pass over counts them as old, not new.

**What Done on a message does not settle, and why.** Done on a message is Done on that message, and
never stands for a reply that may be unread. A reply the page holds keeps its own Done state, which
other devices share, so **1 unread** stays until that reply is marked. A reply counted as posted
since a read that placed the thread stays **1 new**, so Done through a list cannot hide an answer
nothing has brought; so does an unread reply cut from the device's copy (below). Only replies the
page cannot place at all — read long ago or new, it cannot tell — are taken as you say.

**Done is the message's, in every view.** A message marked Done, or put back, in Main, All, a thread,
the Pinned list or either column is drawn so at once in every other view the page holds: Main or All
loaded earlier in the session, a thread opened before, the right column's thread while two columns are
put away or show their cards, and the cards' counts of unread replies. Nothing is read for it. A Done or
an Undo the server refuses is taken back in all of them, both columns included whatever the right one
did while it was on its way: its thread closed or opened again, or two columns put away or brought
back. `#306 done-stale-across-views`; `make -C vibe-talk done-sync-browser` checks it in Chromium on a
phone, frame by frame as the view is chosen. A refusal takes the message back to what the server holds
for it by this page's writes (a Done made on another device meanwhile is not seen until a read), which
is not always how it was before the act refused: **Undo** pressed while a Done is still being saved,
both refused, leaves the message not Done, and a Reply on it then writes its Done before the chat
service is asked anything (`#326 refused-undo-restores-done`). A refusal that arrives while a later
**Done** or **Undo** of the same message is still on its way leaves that later act drawn, and the
**Undo** chip, once pressed, does not come back when the Done it took back is saved, nor does a refused
Undo take away the chip of a Done made while it was on its way. A Done or an Undo that fails in the
page before its write is sent takes back exactly what it changed, and no wait on it is left hanging. A
view drawn for the first time while a Done or an Undo is on its way draws it as made — a thread opened
on the right just after a Done in All, two columns turned on meanwhile — and under **Hide read** on a
chat service without threads a Done the server refuses brings its row back at once, where it stood,
even if a to-do read landed meanwhile (`#327 done-races-remaining`).

So it is with what a message says. A view shown again, and the other column, draw the words a read of
another view brought: an agent's placeholder edited into its answer and read in its thread is the
answer on Main too, as Main is shown again or beside the thread, with no read of Main's own. A copy
that says the same, in a new object or with its fields in another order, draws nothing again. The
thread list's cards still wait for their own read (`#333 page-live-reads-remainder`).

Known limits of the counts (`#222 unread-replies`):
- A reply the page never held that is marked Done on another device still counts as new on its
  message until a read of All or of the thread brings it: Main's refresh names Done replies by id,
  and the page cannot tell which of a thread's unknown replies those are.
- Your own reply posted from another client counts as **1 new** until such a read brings it — the
  read behind Main above, at most five minutes later, or a tap.
- On Slack a refresh of Main between full reads may not carry a message's new reply count; the next
  full refresh, at most forty-five seconds later, does.
- A Slack thread past the ten All brings replies for, whose replies this device has never held, says
  **N new** until it is opened or its message is marked Done, or until new activity puts it among the
  ten and a read of All brings its replies. On a fresh device, a busy channel can show many such
  messages under **Hide read** at first; **Mark read through here** on Main clears them at once. Done
  there is this device's: another device that never held those replies still counts them.
- The device keeps the newest 120 messages of a channel. After a reload, a read reply cut from that
  copy counts as old, and an unread one as **new**, so its message stays under **Hide read** until a
  read of the thread or of All brings the reply back.
- A copy saved on the device by an earlier version of the page is placed afresh once: All is read
  behind Main, and a message whose replies Done had settled may say **N new** again until it is
  marked Done once more.

**Reactions show under each message.** Where the chat service reports them, a message's emoji
reactions appear as a row of small chips under its text, each the emoji and how many reacted with it
— a chat bridge's 👀 when it has a message and ✅ once the message reached the agent, for example.
They are read-only: who else reacted is not shown, and nothing here reacts. A custom emoji shows its
name between colons. Where the service says who reacted, a chip you are among is outlined in the
accent colour, as Slack draws your own; Slack does, once `owner_user_id` names your account. A post
combined from several messages shows one row of chips, each emoji counted over all of them, and
yours if you reacted to any of them. Reactions reach the page with the next read, so they can trail
the message by a refresh. Discord, Slack and a compatible bridge report them; see
[Slack](#slack) for what the Slack backend reads.

**An edited message says so.** `#320 slack-edited-mark`. Where the chat service reports that a
message was changed after it was sent — Slack and Discord both do, and a bridge that passes their
edit time through — the row shows **(edited)** after its time, in the time's own muted ink. Hovering
it says when the last edit was; on a phone, press and hold the message and its details say it. A
post combined from several messages is marked if any of them was edited. The mark is never read
aloud and a search does not match it; the voice agent is told a message was edited, so it can say so
when you ask. A service that does not report edits shows no mark, as before.

**Empty messages are left out.** `#386 hide-empty-messages`. A message with no text but white space,
no reaction, and not the first message of a thread somebody has answered draws no row in any view, is
not counted as unread, and is never read aloud or passed to the voice agent as news. A file posted
with no words is not empty where it reaches the page as a line naming the file, as Slack's do; a
Discord post that is only a file or an embed reaches it with nothing in it, so it is hidden too
(`#387 discord-file-posts`). **Empty messages** in Settings, beside **Mark-read automatically**, is
on by default; turned off, every empty message is drawn again. It is this browser's own choice.

**An agent's own heading moves into the header.** Agents posting through one shared account often
open a message with who they are, a title and a time — `[build-bot coordinator] Backup check, 10:52
PM ET. All shards are synced.` That first line is drawn in the row's header instead: the tag in quiet
italics, the title in bold and the time after an `@`, beside the row's own time where a wide screen
has room, and as the row's first line under the buttons where it does not, as on a phone. Nothing is
dropped either way, and copying, searching and reading aloud use the message as written. **Rich
headers** in Settings turns it off, and every first line is drawn as written. See
[Rich headers](#rich-headers).

**A normal text box at the bottom.** Scroll below the newest message to write to the channel or
selected thread. **Send** posts without requiring a message to reply to. Drafts are kept separately
for each channel and thread. This composer scrolls with history.

**Sending responds immediately.** Normal messages and replies appear locally with a sending
indicator, leaving the composer ready for the next message. Confirmation replaces that indicator
with the delivered message. A failed or interrupted send keeps its text and offers a manual retry;
partially sent messages retain the remaining text. When delivery is unconfirmed, check the history
before retrying because the chat service may have received the message. Reopening the app restores
unfinished sends without sending them again automatically.

**Messages leave in the order you wrote them** (`#277 send-order`). Messages to the same place — the
channel, or one thread in it — go one at a time, in the order they were written. While an earlier
one is still sending, waiting to go again, still being confirmed, or not sent, the ones after it
wait, and each says what it is waiting behind and why ("Waiting to send… “A” goes first, and goes
again in 6 s."). When the earlier one is sent they follow in order; **Dismiss** or **Edit** on it
lets the next one go. A send that may already have posted is the exception
(`#3507 uncertain-send-blocks-later`): when the app couldn't confirm it and nothing is going to
try again on its own, the messages after it go out rather than waiting for you to check the thread,
and its row says so. A confirmation that never settles can't keep the queue for good either. After
six asks that couldn't settle an accepted post while the server was reachable — the outcome route
answering errors, say, while everything else works — the row becomes may-have-posted and what's
behind it drains. Asks that never reached the server don't count towards that, so a long stretch
offline still confirms on reconnect rather than handing you a row to adjudicate. A send the app
holds as not sent, a permanent refusal among them, does still hold its queue, because that's what
keeps its **Retry** landing where you wrote it; the line is the state the app holds the send in,
so a post once known not to have landed is passed over too once a reload or a changed sign-in
leaves it merely unconfirmed. The uncertain send still never re-posts by itself. If it hadn't
landed after all and you retry it once the later messages have gone, it lands after them. A message that is waiting can
itself be edited or dismissed, but not sent ahead of the one in front of it. A thread does not wait
for the channel or for another thread, nor one channel for another. A reply to a message that came
in live, whose thread is not known yet, can still go anywhere in its
channel, so everything written after it there waits until it has been placed and sent, dismissed or
edited, even when finding out where it goes failed; a read that failed for a moment is tried again
on its own. Where the chat service can recognise a repeated request, a send whose answer was lost
goes again on its own, under the same request id, after 3, 6 and 12 seconds and then every 20
seconds, six times in all, each wait counted from when the failed try started, so a try a slow
service took half a minute to fail goes again at once; then it waits for **Retry**. Reopening the
app sends nothing on its own and keeps the order: a message that was waiting behind one the app
holds as not sent still waits, while the next message behind an unconfirmed one waits for a
**Retry** of its own, with everything after it still behind it. The server keeps the same order: it
posts to each destination one at a time, in the order the posts reached it, the parts of a long
post together. A post holds its destination until the chat service answers it, even after the app
has stopped waiting for it, so a
retry cannot overtake the attempt it repeats — up to the server's own deadline for one request to
the chat service (`request_timeout_seconds`, 20 seconds by default). Past that deadline the server
stops waiting, and the next post can reach a slow bridge that is still working on the first.

**Taking a failed send back** (`#193 compose-draft-loss`). What you type in the channel's box, a
thread's, Reply and the call's box is saved as you type and comes back after a reload or a sign-in.
A send that did not go through stays in the outbox with these actions:

- **Retry** sends it again, as before.
- **Edit** puts the unsent text back in the box it came from: the channel's or the thread's, or Reply
  on the message it answered, with "Start a new thread" ticked if that is how it was sent. The send
  leaves the outbox. If that box already holds a draft, the text goes under it after a blank line,
  and the box says so. Nothing is overwritten. Edit on a thread's message in All opens the thread.
  Edit is offered only on a send that was refused or never left the device. A send whose delivery
  is unconfirmed may already be in the channel, so it offers Retry and Dismiss instead: where the
  chat service supports it, Retry repeats the same request and cannot post the message twice, and
  sending the words again from the box would be a new message. If the browser cannot save the text
  as a draft, Edit leaves the send in the outbox and says so.
- **Dismiss** takes the send out of the outbox. For 15 seconds an **Undo dismiss** chip naming the
  message puts it back as it was. After that the message is still kept on this device for 7 days
  (the newest 10) under **Settings → Recently dismissed**. Tap one there to read it whole, copy it,
  or **Put back** to return it to its channel's outbox; **Forget these now** clears the list. If the browser cannot keep that
  copy, the page says Undo works only until it is reloaded.

A message with a saved reply draft shows **Draft**, with a pencil, just left of its Reply. This
works in Main, All, a thread and either column. Tap it to reopen Reply with the draft. It goes away
when the draft is sent or emptied.

**Drafts stay on the device you typed them on.** They are kept in this browser's storage and are
not synced, so a draft started on the phone is not on the laptop. Syncing drafts between devices
is not supported yet.

**A long message stays one message where it can.** A message is cut into parts only when it is
longer than the chat service accepts in one message, and each service is measured its own way:
Discord takes 2,000 characters, Google Chat 32,000 bytes, and Slack 40,000 characters, with a bridge
in front of a service taking what its operator configured (see `max_post_chars` and `max_post_bytes`
under [Configuration](#configuration)). When a message to the channel itself still has to be cut,
Google Chat and Slack post the first part in the channel and the rest as replies in that part's
thread; Discord posts the parts one after another, and only the first answers the message you
replied to. A message sent into a thread keeps every part in that thread. If a part fails, the
unsent rest is retried into the same thread (`#263 post-split-per-provider`). With **Show
messages sent seconds apart as one** on, the page shows the parts as one row again: the first
part, a thread's root by then, heads a row with its author's replies in its own thread that came
within five seconds of each other (`#463 slack-text-fidelity`).

**A refused message says why.** When the chat service refuses a message (an HTTP 4xx answer), its
row in the outbox says **Not sent** and gives the reason in plain words, for example "Google Chat
refused this message: it contains @Ada, which would notify someone." It is not sent again on its
own, because the same words would be refused the same way: use **Edit** to change it, or
**Dismiss**. The server log records each refusal at WARN with the service's reason and the
message's size, never its words (`#444 send-refusal-reason`).

**Names written with @ never notify anyone in Google Chat.** A bridge serving Google Chat refuses
a message holding text Google Chat could turn into a mention, such as `@Ada` or `<users/123>`,
which a quoted message or a reply that addresses someone often holds. So vibe-talk puts an invisible
word joiner (U+2060) after the `@` or `<` before sending to a provider with
`markup = "google-chat"`. The message reads the same and goes, and nobody is notified. An e-mail
address is left alone (`#445 gchat-mention-defuse`).

## Installing the reader

Serve vibe-talk over HTTPS, open it (the app is the page at `/`) in Chrome on Android, and choose
**Install app** from the browser menu. The installed app uses vibe-talk's speech-bubble icon and
opens in a standalone window. If an older shortcut still has a blank or generic icon, remove it and
install again.

**Two deployments, two names.** Each deployment is its own origin, so installing the app from two
of them gives two apps, and both used to be called vibe-talk. `#343 pwa-app-name`: set
`[server] app_name` (or `VIBE_TALK_APP_NAME`) on each deployment, for example `vibe-talk work` and
`vibe-talk home`, and the two are told apart by it. It is the name an install offers and the app
switcher shows, the browser tab's title, and the heading of the sign-in screen. `short_name` (or
`VIBE_TALK_APP_SHORT_NAME`) is the label under the icon — on Android from the manifest, on iOS from
the page's `apple-mobile-web-app-title` — where a launcher shows about a dozen characters; it
defaults to `app_name`. Both default to `vibe-talk`, so a deployment that sets neither serves the
manifest it always did. Nothing else changes: the manifest's `id`, `start_url` and `scope` stay as
they are, so a renamed app is the same app, not a second one. An app installed before the name
changed takes the new one only when the browser next updates it from the manifest, which on
Android happens on a later launch rather than at once, and Chrome may ask before renaming an
installed app or not rename it at all. If the old name stays, remove the app and install it again;
on iOS, where a home-screen name is fixed when the page is added, add it again.

**`/voice` forwards to `/`.** The app lived at `/voice` until `#302 root-is-the-app`, while `/`
served an older, smaller page that is now gone. `/voice` and `/voice/` answer `302 Found` to `/`
with the query string kept, and the browser carries the fragment over, so a bookmark such as
`/voice?x=1#y` lands on `/?x=1#y`. It is a 302 rather than a 301 because a browser keeps a 301
indefinitely: it would outlive a rollback and the day the pointer is removed, where a 302 sent
`no-cache` is asked for again each time. An app installed from `/voice` keeps working and keeps its
identity: the manifest's `id` is still `/voice` while its `start_url` is now `/`, and Chromium
matches an installed app to its manifest by `id`, so the next manifest update moves that app's
`start_url` to `/`. Until then it launches `/voice`, is forwarded, and stays in its window, because
both addresses are inside the manifest's `scope`, `/`.

**Links into the app.** `#462 webapp-deep-links`: the page at `/` takes query arguments that
say where to open, and its address keeps saying where the reader is as they move (replaced in
step, so the Back stack is unchanged):

```
/?c=<channel>&v=<view>&t=<thread>&m=<provider>:<channel>:<message>[:<thread>]
```

`v` is `main`, `all`, `threads` (the thread list), `thread` (with `t`) or `columns` (with `t`
on the right). `v=voice` is read and refused politely: a link never starts a call. `m` names
one message to open on, highlighted: its service's name, then the upstream's own channel and
message ids as vibe-talk canonically derives them (Discord snowflakes verbatim; a Slack `ts`
losslessly encoded), each part percent-encoded. A message not yet loaded is fetched around,
walking back page by page as a jump to a replied-to message does. A link read at load wins
over the device's restored view; unknown values are ignored one by one.

The ⋯ menu's **Copy vibe-talk link** copies such an address for its message (its thread for a
reply, Main otherwise), beside **Open in \<service\>** and **Copy \<service\> link**, which name the
message in the service it came from. Durability: a link names no server-local row and no
session, so any vibe-talk server connected to the same upstream resolves the same link, and a
reboot does not break it; the provider part only says which service's ids follow. A link
carries ids only, never message text, and still needs the deployment's token to read anything.

For Slack, **Settings → Screen and keys → Opening links** chooses where **Open in Slack**
opens on this device: in the browser (the default — a new tab at the permalink) or in Slack's
own application by its `slack://` address, which leaves no tab standing behind from the
browser's handoff to the application. The choice is kept on the device only, along with the
rest of that section: a page cannot tell whether the application is installed without asking
it to open, so choosing the application is the owner's word that it is there. A copied link
is the web address either way, the one that opens for anybody; where the application ignores
the message part of its address it still opens the message's channel, and where no team has
been learned yet the web address opens as it always did. Other services have no such scheme
and are unchanged (`#481 slack-app-deep-link`).

**A message in a window of its own.** On a desk (the desktop layout: a wide window and a mouse),
the ⋯ menu's **Open in window** pops the message out into a small window beside this one, to keep
a message that cites several others open as an index (`#2863 vibe-talk-message-pop-out`). The
page draws the window itself, from its own stylesheet; nothing runs in it, so it opens no second
connection and loads nothing else. Each message link clicked there brings its message up in the
main window, in the view on screen where that view can show it, marked as the linked message, one
Back step each; the pop-out stays as it was. When the main window reloads or closes, the pop-out
says so and its links stop working; reopen the message from its ⋯ menu. On a phone the item is
not offered, since a new window there is only a new tab.

The manifest asks browsers that support `display_override` (including Chrome Android) for
`standalone`, while retaining `display: browser` as the standards-defined fallback. Safari on iOS
currently ignores `display_override`, and this page deliberately does not opt into Apple's
standalone meta mode: it therefore remains in browser mode, preserving the established microphone
permission fallback instead of risking repeated prompts after app switches.

Installation does not add offline access, and there is no service worker. What makes a launch
fast is the browser's ordinary HTTP cache, holding only the page's public files. Every script,
stylesheet and icon the page names carries the hash of its own bytes (`/voice.js?v=<hash>`) and is
`immutable` under that URL, so the browser never asks for it again. The page and the manifest
are revalidated on every load (`no-cache` with an ETag, answered `304` when unchanged). Launching
the installed app therefore costs one small request for the page when nothing was deployed, and
after a deploy only the files that changed. The plain URLs (`/voice.js`) still work, revalidated,
for an app installed before this. A page left open across a deploy keeps running its old script, so
every timeline read says which script the server now serves (`page_build`, the same hash), and a page
loaded under another one shows **New version — reload** on the line over the list and names both
builds in Settings under Server (`#529 page-build-stale-notice`). It reloads only when pressed, never
by itself. The server applies `Cache-Control: no-store` centrally to all
`/api/` and `/mcp` responses, including errors. Transcripts, minted session URLs, and API responses
are never placed in Cache Storage or any other browser-managed HTTP cache. The installed app still
requires the server to be reachable to load at all.

To ask Chrome's own installability engine about the checked-out server, run:

```sh
make -C vibe-talk pwa-installability
```

It builds the release binary, starts it on a loopback port and asks Chromium, at an Android
viewport, about the app at `/` and about `/voice`: no manifest or installability errors at either,
Chromium's own resolved manifest saying `start_url` `/`, `scope` `/` and `id` `/voice`, the 302 from
`/voice?x=1#y` landing on `/?x=1#y`, and every one of those addresses inside the scope. It uses
Playwright's Chromium by default and prints its version. Set `VIBE_TALK_CHROMIUM=/path/to/chrome`
to use a particular Chrome build, or run
`python3 vibe-talk/tests/pwa_installability.py --url https://your-host/` to inspect a deployed
origin. A green result is Chromium's verdict; it is not proof that a physical phone displayed the
menu item or launched the app.

### Saved messages on this device

Opening the channel view used to mean a blank list until the server answered. The app now keeps a
bounded snapshot of the channel rows it has already shown, in `localStorage` under
`vibe-talk.voice.message-cache`, and draws it immediately on the next visit:

- **Drawn before the network.** The rows appear as soon as the page loads, with a pill over the top
  of the list saying `Saved 14:02 · refreshing…`. It disappears once the refresh lands.
- **One read to catch up.** A cold start makes one newest-page read, for the channel and view on
  screen only, and merges it in without duplicating rows. Rows the server no longer returns are
  dropped. It does not refetch every saved channel or walk back through history. After that, the
  live stream and the regular poll keep the view current.
- **Views are local.** The snapshot keeps one store per channel. Switching among Main, All and a
  thread already read is redrawn from that store without a request.
- **Says when it is current.** After a read the pill says `Updated HH:MM`, or `Live · updated
  HH:MM` while the live stream is attached, with `· refreshing…` while a read is in flight. A live
  message moves the time forward.
- **Covers nothing.** While the pill is up the list starts below it and the search glass beside it
  (`#324 live-pill-covers-row`): the list's top edge sits at the foot of their line, so no row, chip
  or date rule ever scrolls under them, and entering a thread lands its first row with the date rule
  above it in view. It used to be room at the head of the list, which scrolled away, and on a phone
  the pill then stood over a thread's date rule or an unread chip in Main.
- **Honest when stale.** If the refresh cannot reach the server, the rows stay and the pill says
  `Offline · showing messages saved …`. A server error says `Refresh failed · …`.
- **Bounded.** At most 120 messages and 120 thread cards per channel, 12 channels (the least
  recently used goes first) and about 600,000 characters in total. When storage is full the
  snapshot shrinks, and unsent messages in the outbox always win the space. A damaged entry is
  discarded rather than drawn.
- **Tied to the token.** The snapshot records a fingerprint of the token that read it. Signing
  out, saving a different token (on either page, or in another tab), or a `401`, or a `403` on a
  read, removes it. A channel dropped from the server's configuration is pruned.
- **Not a cursor store.** Provider paging cursors expire, so they are never saved. Scrolling above
  the saved rows waits for the first live read.

This is chat text at rest in the browser profile. Anyone who can open that profile can read the
most recent rows until the token is changed or you sign out. It is not an offline mode: without an
app-shell service worker the page itself cannot load with no network, only keep what it has.

### Reopening where you left off

A phone closes an installed app whenever it needs the memory, and reopening it used to land on the
call view, in Main, at the newest message. The app now keeps one small record in `localStorage`
under `vibe-talk.voice.ui-state` and reopens on it:

- **The call or the channel**, whichever was up. Settings, Help and Reply are not reopened; a
  reply's draft is kept, as before.
- **Main, All or the thread** that was open, in the channel that was selected, with the thread's
  name in its heading.
- **The view you chose in every other channel.** Main, All or a thread chosen in a channel is that
  channel's, so changing to it — in the same session or after a reopen — opens it there, with the
  one read of that view a channel change makes. All is kept when you pick it, so a channel you put
  back in All stays there whatever the default is. A channel you have not chosen a view in opens in
  All where its chat service has threads and in Main where it has none. The 50 channels most
  recently on screen keep their choice, and fewer when long thread roots would make the record
  large; the least recently used give theirs up first.
- **The read mode**: Show read, Fold read or Hide read.
- **The message you were reading**, at the same height on the screen — the message, not a pixel
  offset. If you were on the newest message, or yours is no longer on the device, the newest.
- **One read.** The reopened view is drawn from the saved messages first, and the single newest-page
  read of a cold start is that view's. It waits until the server has accepted the token and the live
  stream has attached, or three seconds have passed without it, so a refused token is reported as
  such, and the stream's replay of what changed while the app was closed costs no second read.
- **Checked on the way back.** A channel no longer listed, a thread the device no longer knows of, or
  a chat service that no longer has threads falls back to the default, and a damaged record is
  discarded. A thread is known while the device keeps that channel's saved messages; once it has
  fallen back, the channel stays in its default until you choose again. The record is tied to the
  token like the snapshot, and goes with it; a channel the server stops listing loses its choice
  when it loses its saved messages. A record from before each channel kept its own view is carried
  forward: the view it held, if you had chosen it, becomes that channel's choice.
- **Each window its own** (`#265 window-channel-memory`). `localStorage` is shared by every window
  of the app, so with two windows open a reload used to come back on whatever the window that wrote
  last had shown. The selected channel and this record are now also kept in each window's own
  `sessionStorage`, which survives a reload of that window and is read first: two windows left on
  two channels, or on one channel in two views, each come back where they were. A new window has
  nothing of its own and opens from the shared copy, on the channel chosen last in any window;
  reloading a window does not count as choosing. The read mode is a device-wide preference and
  comes from the shared copy, and a view chosen in another window still applies in a channel this
  window has not chosen one in. What the right column shows in two columns is not kept across a
  reload, as before. The layout — one column, the thread list or two columns (`#281 view-keys`) — is
  kept the same way, under `vibe-talk.voice.columns`: each window reloads in its own of the four
  views, and a new window opens in the one chosen last. What a window's thread list and two columns
  were chosen from — where Esc and the layout button go back to — is its own alone, under
  `vibe-talk.voice.columns-before` in its `sessionStorage`.

`make -C vibe-talk offline-cache-browser` walks that whole sequence in a real Chromium at an
Android phone's size, against a loopback fake API. Pass `SCREENSHOTS=/tmp/shots` to keep one PNG
per step.

## Reading messages with a device voice

To use **Read** in the message view without an ElevenLabs account or conversational agent, add
this to the server configuration and restart it:

```toml
[read_aloud]
backend = "browser"
```

Reload the phone page, open the message view, press **Read**, and tap a message. Tap that message
again to stop it, or tap another to switch. **Stop** leaves reading mode; **Pace** changes the
speed. A combined row is read in order, and messages are marked read only after playback finishes.
This works independently of the conversational voice mode and per-message summarisation.

**Reading pace.** Pace offers only what the voice that reads can deliver. Each backend states its
range beside the code that has to deliver it (`speech::Pacing`), the page reads it from client-config,
and the server holds every request to it again. ElevenLabs itself accepts 70% to 120%; the server
makes up the rest of 50% to 200% on the finished audio, at the same pitch, and Pace then shows red
with the words "Sped up". The range was measured with 90 recordings of read English (1,956 words) put
through that step and a speech recogniser: words it got wrong were 69 untouched, 65 at 50%, 69 at 150%,
78 at 175% and 86 at 200%. A stretch by 2.0, as 240% would need, gave 145, which is why it stops at 200%.

Chrome on Android exposes the installed Android text-to-speech service through the Web Speech
API. The page selects a voice the browser reports as local, loads voices as they become available,
and starts playback from a tap. If no voice is available, install or download a voice in Android's
text-to-speech settings and try again. Embedded Android WebViews do not support this API; open
the page in Chrome instead. Keep the page visible while listening: background and locked-screen
playback depend on the browser and are not guaranteed.

The app makes no ElevenLabs speech request in browser mode. The phone's configured speech engine
controls its own processing: Chromium's `localService` flag does not prove that every Android
engine stays offline. Choose a downloaded offline voice and check it in airplane mode when that
distinction matters. Browser automation verifies the interaction with a simulated speech engine;
the opt-in physical-device check below verifies the audible output itself.

### Checking the audio an Android device actually emits

`scripts/android-device-speech.py` closes the gap between a JavaScript call to `speak()` and sound
that can be understood. It drives the real served app in Android Chrome over ADB, selects
device speech, records Android's rendered playback, converts it to mono PCM, rejects silence and
clipping, and passes the recording to an STT adapter. The run fails if the detected language does
not match Chrome's language or if the recognised words do not match the selected message.

The device must have USB debugging enabled and Chrome open. Python Playwright, ADB and ffmpeg are
the host dependencies. The STT adapter is an executable outside this repository: it receives the
WAV path as its only argument and prints JSON containing `text`, `language`, and optionally numeric
`confidence`. This keeps local models, service credentials, and deployment-specific routing out of
the reusable source tree.

```sh
cd vibe-talk
VIBE_TALK_WRITE_TOKEN=... scripts/android-device-speech.py \
  --url https://vibe-talk.example.invalid/ \
  --serial ANDROID_SERIAL \
  --transcriber /path/to/stt-adapter
```

The token is accepted only through the environment and is placed into that Chrome origin through
the debugging connection; it is never put on the command line or printed. By default the harness
uses Android `screenrecord` only when its help explicitly advertises internal playback capture. On
other devices, `--capture-adapter PATH` supplies a recorder; it is called as
`PATH DURATION_SECONDS OUTPUT_PATH` and may, for example, record the phone's speaker through a host
microphone. `--channel`, `--message-id`, and `--message-index` choose a known row. Run `--help` for
all defaults and applicability.

Artifacts—including the source text and STT result—go under the gitignored
`debug/android-device-speech/` directory by default. `--signal-only` is useful for diagnosing the
capture route, but it deliberately does not count as the language regression. The evaluator's
silence, clean-signal, wrong-language, unrelated-words, and malformed-STT negative controls run in
the ordinary `make validate` suite through `--self-test` and need no device.

Omitting `[read_aloud]`, or setting `backend = "elevenlabs"`, preserves server-generated ElevenLabs
audio and its existing voice configuration. A deployment whose conversational backend speaks the
public `vibe-talk-v1` WebSocket protocol can set `backend = "conversation"`; the server sends the
message as a text turn, collects the agent's 24 kHz PCM response, and returns WAV audio. When a
server-audio backend is available, the channel bar offers an instant device/agent selector.
`read_aloud.websocket_url` may name a server-only route to that same agent when the browser-facing
conversation URL goes through a different ingress. It is also where this server asks the bridge
whether it takes a recap (`#331 resume-on-websocket`; see [Resuming on the websocket
backend](#resuming-on-the-websocket-backend)), whatever `read_aloud.backend` is.

The page plays a prepared read **as it arrives**. It fetches the audio itself and schedules the
PCM on a Web Audio context, because an `<audio src>` element buffers a streamed WAV by bytes —
Chromium reads about 225 KB of samples, 4.7 seconds of 24 kHz speech, before it starts. Tapping
another message or leaving Read aborts the fetch, and closing that response is what tells the
server to interrupt the agent. A browser without streamed `fetch` bodies or Web Audio falls back to
`<audio>`. `make -C vibe-talk read-aloud-browser` times tap to audible in a real Chromium against
audio streamed at speaking pace, with that `<audio>` fallback as its negative control.

The headless audio checks replace Chromium's final OS audio output stream with its test sink
(`--disable-audio-output`). Decoding, Web Audio scheduling, its playback clock and media-element
buffering remain real, including the slow negative controls. This prevents an unavailable host
sound server from adding seconds to context creation or leaving playback suspended. Audible
output through the phone's physical speaker remains a separate deployment check.

A tap never waits for the whole screen to be prepared (`#191 read-aloud-first-lag`). Turning Read
on prepares every visible message in the background. A tap on a row that is not ready yet sends a
prepare request for that row alone and starts reading it, and the rest of the screen keeps
preparing behind it.

A prepared URL is never played after its ticket has ended (`#290 speech-ticket-refresh`). The
prepare answer says how long its tickets last (`expires_in_seconds`, ten minutes), and the page
counts that from just before it sent the request, so the time the server took to answer shortens
how long the URL is used and never stretches it past the ticket. It counts on two clocks, and a
deadline passed on either has passed: the monotonic clock, which a clock change cannot set back,
and the wall clock, which keeps going while a phone sleeps and the monotonic clock stands still. Each row
keeps its own deadline, because rows are prepared at different times. A row past it is a row with
nothing ready: the screen's preparation asks for it again, and a tap prepares it again once and,
if that fails, reads it by the authenticated route instead of playing a URL the server no longer
accepts.

A long message is read **block by block** (`#376 read-aloud-blocks`): each paragraph, heading, list
item and block quote it is drawn as, a code block as a short description of it, and a table a row at a
time, each cell labelled with its column's header (`#847 read-aloud-table-rows`). The
block being read is lit, the row says `reading 2 of 5`, and a strip over the list offers Previous
and Next. A tap on another block of the message being read jumps there; a tap on the block being
read stops it. The Media Session's previous, next, pause and play (a steering wheel's or a
headset's buttons) do the same; the page plays a silent element beside the read so that the
browser routes those keys to it. The server decides what each block says, from the message itself:
`POST /speech/prepare` lists a message's blocks (`blocks: [{kind, spoken}]`, only when there is more
than one) and block `k` plays from the message's one ticket with `?block=k`; the page finds the
same blocks in the body it drew and lights block `k` only when the two lists of kinds agree. The
next block is asked for as soon as the current one has audio and is scheduled to begin where it
ends, so where the voice generates faster than it speaks a boundary has no gap; a voice that speaks
as it generates pauses at each boundary for as long as its own first audio takes.
`make -C vibe-talk read-aloud-blocks-browser` walks a long message in a real Chromium and measures
every boundary on the audio clock.

A block of more than 60 words is read in **pieces** of whole sentences (`#486 read-aloud-pieces`; a
line typed with a bullet glyph is a piece of its own), and the pieces of a paragraph are **balanced**
(`read-chunk-balance`). For each number of pieces the server takes the most even cut, and accepts it
when the paragraph's longest piece is at most twice its shortest. A paragraph of 61 words that greedy
packing read as 53 words and 8 is now read as 23 and 38. A message that is one paragraph is cut finer,
towards 15 words a piece, so a short message of a few sentences is a few steps rather than one, while
the same paragraph inside a longer message stays one piece. `src/render.rs` (`balance_sentences`) and
`web/voice.js` (`balanceSentences`) apply the same rule, held to `tests/fixtures/read_aloud_pieces.json`.

Inside the block being read, the **sentence being said** is lit too (`#379 read-aloud-sentences`),
underlined as well as coloured. Not by another request per sentence, which would pause at every
full stop on a voice that speaks as it generates: the block's audio is one stream, and the sentence
is the one whose share of the block's characters the reader has reached in the block's audio. The
block's length is its audio's once all of it has arrived, and until then how many characters it
says (`chars`, in the prepare answer) at the voice's speaking rate, measured from the last block
that arrived whole. It uses the CSS Custom Highlight API and changes nothing in the drawn body; a
browser without the API lights the block alone.

The reader keeps its exact place however you leave it (`#3505 reader-exact-resume`). Tapping
a document link by accident and pressing Back finds the reader just where it was, mid-paragraph
with its sentence lit, except paused; Voice, another channel, Main and All, and a reload all
shelve it the same way, as Settings, Help and a voice toggle do, while a thread drill-in still
carries it playing. One press of Resume goes on from the words heard — scaled into a pace you
changed while it was held — and that press is also the first audio the cue asks for. A kept place
lasts two hours. Another voice won't take it up but doesn't throw it away either, so choosing
that voice back cues it; edited or deleted words, and a cue that couldn't be cut into blocks,
start at the message rather than by stale indexes.

Under the arrows the strip draws the read as a **timeline of its blocks**
(`#380 read-aloud-timeline`), the longer ones wider: the blocks heard tinted, the one being read
filled. A tap on one reads from there. Widths follow the square root of how long each block is, and
none is more than twice the mean, so one long block cannot take most of the line
(`read-chunk-balance`). The pieces of one block stand closer together than two blocks do.

The strip's controls are four arrows around the count (`#627 scrubber-thumb-arrows`): fat
Previous and Next **section**, `k of n`, thin Previous and Next **block**, all pointing along the
timeline, each a 44px target, in that order on screen and for Tab (`#442 read-strip-order`). A section
is a message of the row, or a heading and what follows it up to the next; a message with neither steps
by its paragraphs, lists (all their items) and quotes whole, a long paragraph's pieces together.
Previous section goes to where the section being read began, and from its first block to the section
before. The media keys still step a block. It has no Pause or Stop of its own
(`#537 scrub-bar-no-play-pause`). While
a read plays, the bar's Read button is its Pause (Resume while held), with Stop beside it, also in the
slim row kept while the on-screen keyboard is up. Stop ends the read and leaves reading mode in one
tap. On a desk the strip can be moved off what
it covers by the grip at its left: drag it, or focus it and use the arrow keys (Shift for bigger
steps). It stays inside the window and is remembered on that device; a double-click on the grip, or
Home, puts it back on the chips row. On a phone it stays docked.

On a phone the strip of a read playing is a **full-width row on the dock**
(`scrubber-full-width`), its arrows together at the right edge under the thumb: it stands directly on the bottom row (Pace, Stop, Pause), the list ends at its
top edge, and the bar's second row (the gear, the pickers, the Voice/Channel switch) and the floating
chips are hidden, so the list gets their room. Paused, the chips come back on the strip, and the
second row stays hidden, so a pause or a resume never resizes the list's frame or moves the strip.
Stop, or the end of the read, brings everything back. A desk keeps the layout above. On every device
the strip stays up, as it stood, while a jump waits for its block or a read cut off is tried again.

On the server, preparation first looks at messages fetched for the page in the last 30 seconds,
kept in memory (`src/read_ahead.rs`, apart from the voice catch-up's windows in `src/recent.rs`).
It fetches only what is missing:

- outside a thread, one window per channel, shared by preparations that miss at the same time
  (a preparation joins another's fetch only when that window was at least as wide as its own);
- in a thread, the missing messages, four at a time per preparation and eight across all of them.

An edit or deletion an adapter pushes, a deletion a timeline delta reports, and the storage purge
all drop the copy in memory at once. A fetch that was already in flight when that happened keeps
none of what it was told about, so it cannot put the old text back.

The provider warm-up starts at the top of a preparation and is not awaited. Only one runs at a
time, and it is given up after 60 seconds. Each preparation logs one content-free
`read-aloud preparation` line with its phases (`lookup_ms`, `fetch_ms`, `normalize_ms`,
`preparation_ms`, and whether it started the warm-up). The warm-up logs its own `warm_up_ms` when
it ends: at INFO when it worked, and at WARN with the provider's error `code` when it failed or
timed out. A read's audio opens with silence, which `playing` already counts as
audible. So where the page plays through Web Audio, its playback report also carries
`tap_to_speech_ms`: the time to the first sample loud enough to be speech.
`GET /api/v1/client-config` reports the selected backend and playback mode. Rust handlers depend on
`speech::SpeechProvider`; vendor credentials and API details stay in its adapter.

## Setting it up

**If you are setting this up for the first time, start with [`SETUP.md`](SETUP.md)** for the
install, the connection routes (localhost, LAN, SSH, Cloudflare Tunnel, Tailscale, or a work
web proxy), phone installation, and pairing, and run `vibe-talk doctor` before the first start.
Then use [`QUICKSTART.md`](QUICKSTART.md) for the vendor steps. It runs
the six steps — Discord bot, tokens, run it, expose it (optional), ElevenLabs agent, first
conversation — in order, with the exact commands and no gaps to fill in from here. This file is
the reference behind it: what every route does, what the security model is, and where it stops.

Two things are worth knowing before you begin, because they shape everything else:

* **It assumes no infrastructure.** One machine that can run a static binary, or a container
  runtime, is the whole requirement. There is no database to provision, no queue, no reverse
  proxy, no cloud account and no domain. See **From zero** below.
* **What you have to go and get is a short list, and it is the slow part.** Two vendor dashboards
  hand out five values between them and one of those is shown exactly once. See **What you must
  supply** below, which is written as a walkthrough rather than a table for that reason.

## Status: what works, what is stubbed

| Piece | State |
|---|---|
| HTTP server, routing, JSON API | **works** |
| Config file + environment overrides, with validation | **works** |
| Bearer-token auth, read scope vs write scope | **works** |
| **Per-request access log** | **works.** One INFO line per HTTP request, per MCP JSON-RPC message, and per tool call. No credential ever, no channel text above DEBUG. |
| Discord reads, posts, and live messages | **REST reads and posts in use.** Gateway delivery is covered by local WebSocket tests. |
| In-memory Discord for tests and `--fake-discord` | **works** |
| Digest (`/digest`) | **works**, extractive and deterministic (no model call). This is the whole-channel digest, not the per-message summary below. |
| **Per-message summaries and thread names, from one direct HTTP call** (`[summaries.llm]`) | **written, tested against local mocks.** One plain HTTP request per summary or thread name, with no agent harness and no tools: a Messages API call in the Anthropic API's dialect or Google Vertex's, or — with `backend = "meta_gateway"` — a chat-completions call to an AI gateway authenticated by client certificate. See [Summaries](#summaries). |
| Per-message summaries, from the ElevenLabs agent | **written, unit- and integration-tested offline, NEVER RUN AGAINST LIVE ELEVENLABS — and it is what runs when `[summaries.llm]` is absent.** Asks the configured conversational agent in text over its own WebSocket, on a pooled conversation recycled every eight summaries. The frames were read out of the vendor's SDK; the offline tests drive the real socket client against this repository's own mock, which was written from the same reading, so the two agree with each other and not yet with ElevenLabs. The extractive truncating summariser that used to be the default has been **deleted**, so there is nothing to fall back to: a deployment without ElevenLabs credentials still starts, and shows every long message as a **failed** summary — a red row — instead of handing you its opening lines and calling that a summary. |
| Message cache on the server's disk (`[message_cache]`) | **off by default; when an operator turns it on, it is filled, and it answers reads only with `serve = true` as well.** It is filled from write-scope and server-owned reads, and is never filled by the read token. The owner can turn it off or erase it in Settings. It counts what it served and what it would have served, checked against the provider. It has been tested against temporary files and in-memory providers only. The acceptance run on a real deployment, a day of fills with no writer drops, has not been done yet. See [The message cache](#the-message-cache). |
| Semantic random access (`resolve`) | **works**, lexical ranking behind a `Ranker` trait |
| Device speech for the message view's Read control | **prototype.** Uses browser-reported local voices without ElevenLabs credentials. Playback, cancellation, and failures have automated browser coverage; physical-phone audio and background playback remain device checks. |
| Main, All, a selected thread from the bar's picker, and bottom composer | **works.** Native thread endpoints have loopback HTTP tests; a compatible Google Chat bridge has been exercised with real read-only traffic. Browser interaction and layout were checked at two phone sizes. Posting tests use local fakes. |
| **MCP over Streamable HTTP at `/mcp`** | **works.** Bearer-authenticated, stateless, seven listed tools, tested end to end. Never yet driven by a real ElevenLabs agent. |
| ElevenLabs voice agent | **reachable, and currently NOT invoking tools.** A real agent has now been driven headlessly (`scripts/run.sh --smoke-agent`): the signed URL mints, the conversation opens, the agent answers — and it calls no tool, saying its tools "appear to be out of date". In the same conversation ElevenLabs reports our MCP server connected with all five tools visible, so the fault is in the agent's own configuration rather than in this server. |
| **Signed conversation URLs at `/api/v1/signed-url`** | **works against a fake, unverified against live ElevenLabs.** Mints a short-lived signed URL for an agent that has "Enable Authentication" turned on, and the app at `/` is a dependency-free page that uses one. Tested end to end against an in-memory ElevenLabs that refuses a wrong key and an unknown agent, and against a loopback HTTP server that proves the account key travels in a header. |
| Slow path (ask a coding agent for detail) | **seam only.** The route exists and answers HTTP 501 with an explanation. |
| TLS | **not here.** Terminate in front, with whatever you already use — Caddy, nginx, any tunnel, a cloud load balancer — or do not expose it at all. One worked example is below; it is an example, not a requirement. |
| Agent smoke test (`scripts/smoke-agent.py`, `run.sh --smoke-agent`) | **works, and it goes red on the real failure.** Holds a real conversation and fails unless a tool invocation appears in this server's own access log. Manual and opt-in: it costs vendor minutes, so it is in no suite and no CI. |
| Diagnostics route (`GET /api/v1/diagnostics`) | **written, tested against in-memory fakes only.** Re-runs the startup checks on demand and answers a structured report with a remedy on every failure. The Discord and ElevenLabs halves have never met a live vendor. |
| Deployment check (`scripts/verify-deployment.sh`) | **works.** One command, pass/fail, exits non-zero and names the failing check. Runs in CI against the container on every push, including a negative control that requires it to go red. |

Honest summary: everything except the two vendor-facing halves — live Discord and ElevenLabs — is
implemented and tested. Those two are exactly the parts that cannot be tested without credentials.

## What you must supply

Nothing is committed and nothing is hardcoded, so every value below is one you go and get. They
are listed in the order you need them: items 1–4 are what it takes to start the server at all, and
items 5–7 are the voice half, which the Discord half runs perfectly well without.

Have somewhere to paste things before you begin: two of them — the bot token and the ElevenLabs
API key — are shown exactly once and cannot be read back afterwards.

### 1. A Discord bot token

Use a **second, dedicated bot**, separate from whatever your coding agents post with. This one is
held by a server that may end up reachable from the internet, and the blast radius of the two
should not be the same.

1. <https://discord.com/developers/applications> → **New Application**. Name it anything.
2. **Bot** tab → **Reset Token** → **Copy**. That string is `discord.bot_token` /
   `VIBE_TALK_DISCORD_BOT_TOKEN`. It is shown once; paste it somewhere before navigating away.
3. **Bot** tab → **Privileged Gateway Intents** → turn on **MESSAGE CONTENT INTENT** → **Save
   Changes**. See the warning below; this is the one that costs an hour.
4. **OAuth2** → **URL Generator** → scope **`bot`**, then bot permissions **View Channels** and
   **Read Message History** — and **Send Messages** *only* if you want the bridge to be able to
   post. Open the generated URL, pick your server, authorize.

> **Adding the bot to your server is not the same as adding it to the channel.** Authorizing
> the OAuth2 invite puts the bot in the *server*; a **private** channel additionally needs the
> bot, or a role it has, added in that channel's own **Edit Channel → Permissions**. Missing
> that second step is the most common way this server ends up configured for a channel it
> cannot read. The [startup channel probe](#the-startup-channel-probe) now catches it at
> startup instead of letting it surface later as an empty digest.

> **Turn on MESSAGE CONTENT INTENT** while you are in the Developer Portal: **Bot** tab →
> **Privileged Gateway Intents**. It is off by default and it is the highest-cost thing to get
> wrong here, because it does not fail — a bot without it is handed messages whose `content` is
> **empty**, so the channel is found, the message count is right, and every digest line is
> blank, with no error anywhere. It reads as a broken summarizer or a broken server.
>
> Scope, stated honestly: this server reads over the Discord **REST** API, and the documented
> blank-content behaviour is on the **gateway** event path; we have never run against live
> Discord and cannot tell you from experience whether REST is affected on your account.
> Enabling it is one click and removes the question.

### 2. The channel snowflake ids

In the Discord app: **User Settings → Advanced → Developer Mode** on. Then right-click each
channel you want reachable → **Copy Channel ID**. They are 17–20 digit numbers.

Give each one a **label you can say out loud** — it is what you will use in a sentence to a voice
agent, so `lead team` beats `#eng-agents-prod-2`. Labels and ids go in `[[channels]]` or in
`VIBE_TALK_CHANNELS` as `id:label:rw` / `id:label:ro`.

### 3. Your own Discord user id

`discord.owner_user_id` / `VIBE_TALK_DISCORD_OWNER_USER_ID`. With Developer Mode already on,
right-click **your own name** on any message → **Copy User ID**.

**This one cannot be derived from anything the server holds**, which is why it is a setting at all.
The bot token's first segment *is* the bot's user id, so messages the bridge posts for you are
recognised for free — but a bot account has no relationship to the person reading the channel. Set
this and the messages you typed into Discord yourself are drawn as **yours**; leave it unset and
they arrive as some third party's. It is not a secret: a user id rides on every message that
account has ever sent. See **Why your own messages need a setting** below, and note that Settings
in the web app can assign it per account without a restart.

### 4. Two API tokens of your own

These are neither Discord's nor ElevenLabs'. They are what this server demands of *its* callers —
your phone, your voice agent — and they are the whole of what stands between the internet and your
Discord.

```sh
openssl rand -base64 33   # read token  — goes in the phone and in the voice agent
openssl rand -base64 33   # write token — the capability to post as your bot
```

They **must differ** and each must be **at least 24 characters**, or the server refuses to start
rather than coming up weaker than you meant.

### 5. An ElevenLabs API key — only for the voice half

<https://elevenlabs.io/app/settings/api-keys> → **Create API Key** → copy it. It is shown once.

It goes in `elevenlabs.api_key` / `VIBE_TALK_ELEVENLABS_API_KEY` and it is used for two things:
minting the short-lived signed URLs that open a conversation with an authenticated agent, and
reading a message aloud. It is an **account** secret that can spend money, so it never leaves the
server — it travels to ElevenLabs in a header, never in a URL, and is redacted out of every error.

### 6. An ElevenLabs agent id — only for the voice half

<https://elevenlabs.io/app/agents> → create an agent (a default template is fine; keep their
hosted LLM). Open it, and the id is in the dashboard URL — it starts `agent_`. It goes in
`elevenlabs.agent_id` / `VIBE_TALK_ELEVENLABS_AGENT_ID` and is public: it names an agent, not an
account.

### 7. An ElevenLabs voice id — OPTIONAL, and most deployments should skip it

`elevenlabs.voice_id` is **optional and normally left unset**, and the reason is worth knowing
rather than guessing at. An agent and a voice are different objects in ElevenLabs' model: an agent
is a prompt, a model, tools *and* a voice, while the text-to-speech API takes a voice and knows
nothing about agents. With the ElevenLabs read-aloud backend and `voice_id` unset, read-aloud **borrows the configured agent's own
voice** — and the agent's delivery with it, its speed and stability — so a channel message is read
out by the same voice that talks to you, from the one thing you already configured.

Set it only when those two should deliberately **differ**. With neither a voice id nor an agent id
configured, the ElevenLabs backend refuses and names both, rather than falling back to whichever voice the
account happens to list first.

Copy `vibe-talk.example.toml` to `vibe-talk.toml` (gitignored) and fill it in, or pass everything
through the environment. The environment wins over the file, so a container can be given its
secrets without them ever touching a disk.

## From zero

This section assumes you have nothing: no cloud account, no domain, no reverse proxy, no
orchestrator. Three decisions, in order, and only the first is mandatory.

### 1. Run the server somewhere

The minimum is **one machine that can run one process and reach `discord.com` outbound**. There is
no database to provision — durable state, when you turn it on, is a single SQLite file — and
nothing about the deployment is tied to the host: a laptop, a Raspberry Pi, a spare VM and a small
cloud instance are all the same deployment, and moving between them is moving a config file.

Two ways to run it, and neither is preferred:

* **Cargo, on a machine you already have.** A Rust toolchain and Node: `npm ci --prefix contract`
  once (the page build's pinned esbuild), then `cargo run`. The page is built and compiled into the
  binary, so there is no asset directory to serve, and the running server needs no Node.
* **The container image.** `podman build` (or `docker build`) from `vibe-talk/Containerfile`. The
  image runs as a non-root user, contains no configuration, and fails immediately rather than
  starting with defaults if it is given no credentials. Its Node stage builds the page and hands it
  to the Rust stage as `VIBE_TALK_WEB_DIST`, which any build without Node can use the same way:
  `node web/build.mjs --out DIR` elsewhere, then `VIBE_TALK_WEB_DIST=DIR cargo build`. The build
  refuses a directory that was not built from exactly the sources it is compiling.

Both are spelled out under **Running it** below, including the volume mount you need if you want
state to survive a rebuild. If you just want to look at the web app, `--fake-discord` needs no bot
and no network.

### 2. Expose it — OPTIONAL

**You do not have to.** A deployment that is only ever reached over your LAN, or only over
`localhost` through an SSH session, is a supported and complete deployment. The Discord half, the
web app, the API's `/digest` and `/messages` routes and the deployment check all work with no
ingress whatsoever. Skip to step 3 if that is you.

If you do want to reach it from elsewhere, **any** mechanism is fine, because vibe-talk takes no
position on how bytes arrive. The actual requirement is short:

* **a URL a browser can load**, and
* **HTTPS if you want the microphone**, because browsers gate `getUserMedia` on a secure context.
  `localhost` also counts as a secure context, so a local-only setup needs no certificate at all.
* **vibe-talk terminates no TLS itself** and never will. It speaks plain HTTP and expects
  something in front of it if the front is public.

Pick whichever of these you already know, or already run:

| Way in | What it gives you | What it costs |
|---|---|---|
| **Nothing at all** — LAN or `localhost` | The whole application, microphone included over `localhost` | No remote access |
| **SSH reverse tunnel** (`ssh -R`) | A port on a host you already have | You manage TLS on that host, or use it over `localhost` |
| **Reverse proxy with a certificate** — Caddy, nginx, Traefik | HTTPS on a name you control | You need a public host and a domain |
| **A tunnel service** — Cloudflare Tunnel, ngrok, Tailscale Funnel and others | HTTPS with no inbound port open | A vendor account and a dependency on it |
| **A cloud load balancer** | HTTPS in front of a private instance | Cloud account, per-hour cost |
| **A VPN or overlay network** — WireGuard, Tailscale, ZeroTier | Reachable from your devices, exposed to nobody | Every client device must join the network |

**A worked example of one of them** — a Cloudflare Tunnel — is written out under
[Exposing it: one worked example](#exposing-it-one-worked-example) below. It is there because a
complete example is more useful than six partial ones, not because it is recommended over the rest.

Whatever you choose, bind the server to loopback (`VIBE_TALK_BIND=127.0.0.1:8080`, or
`-p 127.0.0.1:8080:8080` under a container runtime) when something else is fronting it, so the
only path in is the one you meant.

**One thing does need a public URL: a hosted voice agent.** ElevenLabs calls the MCP endpoint
machine-to-machine from its own infrastructure, so it must be able to reach your server. If you
are not wiring up a voice agent, that constraint does not apply to you.

### 3. Check it, from the outside

`scripts/verify-deployment.sh --url <wherever it is>` is the same set of checks wherever you point
it, which is the point — run it against `http://127.0.0.1:8080` first and against the public URL
second, and any disagreement is something your ingress did. See **Checking a deployment** below.

### 4. Sign the person's phone in

See [Pairing a phone](#pairing-a-phone): one command prints a link to send them.

## Pairing a phone

`#369 pairing-link`. For an agent that has set a server up for a person and now has to get them
signed in on their phone. Typing a 24-character token on a phone is error-prone, and pasting the
token itself into a chat leaves a permanent credential in that chat's history. A **pairing link**
is the app's address with a single-use code in its fragment, `https://host/#pair=CODE`. The person
opens it and taps **Sign this device in**, which signs that browser in with the write token exactly
as pasting the token into the sign-in form would. Then the link is dead: it works **once**, and
only for **five minutes** (at most ten).

1. Make sure the server is running on this host and reachable from the phone at some address; see
   [From zero](#from-zero). A link to `127.0.0.1` is no use to a phone.
2. Tell vibe-talk that address, once, in its configuration file:

   ```toml
   [server]
   public_url = "https://vibe.example"   # also accepted as public_base_url, or VIBE_TALK_PUBLIC_BASE_URL
   ```

   Or pass `--base-url https://vibe.example` in the last step instead.
3. **On the server's host, run `vibe-talk pair-link` and give the person the link in chat.**

   ```sh
   vibe-talk pair-link            # add --config PATH if the server was started with one
   ```

   It reads the server's whole configuration, so run it as the server runs: the same `--config`,
   and the same environment. A server whose secrets come from a systemd `EnvironmentFile` needs
   them here too, for example `set -a; . /path/to/vibe-talk.env; set +a; vibe-talk pair-link`.

   It prints exactly two lines on standard output, the link and when it expires; send the person
   the link, and tell them it works once, for the next five minutes: open it on the phone and tap
   **Sign this device in**. If they are told it expired or was already used, run it again and send
   the new link.

What `pair-link` does: it reads the write token from the same configuration file and environment
the server reads (see `vibe-talk pair-link --help`), asks the running server on the configuration's
bind address for a code, and prints the link. It never prints the token. `--ttl SECONDS` (1 to
600) changes how long the link works; the default is 300. It sends the token only to an address of
this host (loopback, or one assigned to a local interface), never through a proxy, and follows no
redirect.

**Whoever uses the link first gets the write token**, so it belongs in a conversation only the
person reads. A channel this server bridges is safe from vibe-talk's own read-scope callers, the
hosted voice agent included: a pairing code is redacted from every answer to the read token
(below). It is not safe from anyone else in that channel. If the person is told the link was
already used when they had not opened it, someone else did: every redemption is logged at WARN
with the client's address, and the remedy is to rotate `VIBE_TALK_WRITE_TOKEN`. `pair-link` repeats
this on standard error each time it runs.

What the server and the page do, so it can be judged:

* `POST /api/v1/pair` (write token) mints the code: 32 bytes from the system CSPRNG, base64url.
  The server keeps only its SHA-256, in memory, with its expiry; a restart burns every live code.
  Up to 32 codes may be live at once. The read token is refused, since a code redeems for the write
  token.
* `POST /api/v1/pair/redeem` with `{"code": "..."}` (no token) answers `{"token": "..."}` once for
  a live code and burns it, comparing against every live hash without an early exit. Every refusal,
  whether the code is unknown, expired, used or malformed, is the same `410 pairing_link_invalid`,
  and each counts against the client's address: after ten in a minute, that address's further
  failures get `429` for the rest of the minute. A live code is still granted, because **behind a
  reverse proxy every client has the proxy's address** and one person's failures must not lock
  everyone out of pairing. An IPv6 client is counted by its /64. A hundred failures in a minute
  from all clients together burn every live code, so even a code partly seen somewhere cannot be
  finished by guessing, from one address or many; mint a new one. The flip side: someone sending
  junk redemptions steadily can keep links failing. Each burn is logged at WARN, and the person can
  still paste the token into the sign-in form. The 256-bit code is what stops guessing outright.
* **A read-scope caller is never sent a code, and no model is handed one.** Every answer under
  `/api/` and `/mcp` to the read token, live streams included, has the run of code characters after
  any `pair=` replaced with `[redacted]` as it leaves the server, whichever route produced it: a
  message, its rendered HTML, a thread's title, an MCP tool's text, a summary. Any run, however
  short, so a preview that cuts a code off shows none of it. Such answers carry no
  `Content-Length`; the connection frames them. Channel text handed to a model (a summariser's
  vendor, the voice agent's tools, a thread namer) is redacted the same way before it leaves. The
  write token's own reader is sent the text as it is.
* The page takes the code out of its own address with `history.replaceState` before it makes any
  request, so it is not left in the address bar, the session history or a bookmark. A fragment is
  never sent to a server, so the code reaches no access log; it travels only in the body of the one
  redemption. The page redeems only when the person taps **Sign this device in**, never on load, so
  a link scanner that runs pages cannot spend the link or receive the token. **Not now** leaves it
  unspent. A second link opened in a tab already showing the app is offered the same way.
* The log names each code by the first eight hex digits of its hash when it is minted, redeemed
  or expires. Neither a code nor a token is logged.
* A redeemed link is as good as the write token itself, for as long as that token is. Signing a
  phone out for good means rotating `VIBE_TALK_WRITE_TOKEN`, as it always has. A browser may keep
  the address it was first opened at in its global history even after the page has removed the
  fragment, which matters only while a code is still live.

## The owner's prompts in one go

An agent that needs a record of everything the owner asked for in the last K hours
runs:

```sh
vibe-talk prompts --hours K
```

It prints ONLY the owner's own messages (the configured owner user ids), thread
replies included, oldest first, with ET times, the channel, and the thread each
message belongs to. `--since <time>` names the window start instead, `--channel`
accepts a channel id, label, alias, or name with or without a leading `#`, and
`--json` prints structured JSON for agents. It is never filtered for system traffic
and takes no `--include-system` flag (`#3468`), because an owner reply in a definition
thread is intent no server has surfaced yet; `search --mine` keeps the same exemption
in every form.

The command reads ONLY the local message cache file: it starts no server and makes
no provider API calls, so it never competes with the live instance for the
provider's rate limit. Where the cache may be incomplete for a thread in the
window, the output says so and names the thread instead of fetching upstream.

With no flags on a host where the instance is installed, configuration is found by
discovery: `--config` or `$VIBE_TALK_CONFIG` wins, then the first of `app.toml`,
`vibe-talk.toml`, `config.toml` under `$XDG_CONFIG_HOME/vibe-talk`,
`$XDG_CONFIG_HOME/vibe-talk-slack`, `~/.config/vibe-talk` or
`~/.config/vibe-talk-slack`, then `./vibe-talk.toml`; a `*-overlay.toml` beside
the file found layers over it, as for the server.
When nothing is found, the error names every path it looked for. The owner's
messages are the single source of their intent and requests: check them before
saying everything asked is done.

## Running it

Locally, without touching Discord at all:

```sh
cd vibe-talk
npm ci --prefix contract    # once, and after contract/package-lock.json changes: the page build's tools
cargo run -- --config vibe-talk.toml --fake-discord
```

`--fake-discord` serves in-memory channels seeded with a dozen deliberately long-winded agent
messages, and logs a warning on every start. It is how you look at the web app without a bot.
The seed is verbose on purpose: two cheerful one-liners make the API's `/digest` and `/messages`
routes look like they work when neither of them had anything to do.

Against real Discord — **note that this is very nearly first contact.** The Discord client is
unit-tested and the whole server is end-to-end tested against an in-memory fake. Exactly one path
has been exercised against `discord.com` itself: the startup probe was run with a deliberately
invalid bot token and Discord answered **401**, which the probe classified and reported correctly.
Nothing else — no authenticated read, no post, and none of the 403/404 classifications — has ever
reached the real API. If something breaks here it is the untested seam finally being tested, not
a regression:

```sh
cargo run -- --config vibe-talk.toml
```

Then open `http://<host>:8080/`. The app opens on its sign-in screen: paste one of **this
deployment's own** two tokens into **Write token** and press **Save token**. The field is named for
the write token because replying and talking to the agent need it, but it takes either; Settings'
**Forget token and sign out** is how you change it later. Not the bot token and not the ElevenLabs
key: neither is ever entered into the page. `VIBE_TALK_READ_TOKEN` is enough to read, search and
listen; `VIBE_TALK_WRITE_TOKEN` is what replying from the page needs, and what the app needs to
start a conversation at all. `/api/v1/client-config` accepts both, so a read token loads the whole
interface and then fails at the first write, which is why both refusals now name the scope. Its
`token_scope` field (`read` or `write`) names the scope of the token that asked — nothing the caller
did not already hold — and the page uses it only to skip what a read token cannot have: with one,
Settings says stored conversations need the write-scope token rather than asking for them and
logging a 403. It is stored per browser **and per hostname**, so a second URL onto the same
deployment asks again. Once a token is stored, a reload never shows the sign-in screen while it checks
the token (`#625 signin-flash`): the page opens on the channel it saved, or on an empty frame saying
"Checking your token…" when it saved none, and the sign-in screen comes back only if the server
refuses the token.

### Podman

Build from the repository root so Cargo can read the sibling Rust path dependencies.
The root `.dockerignore` excludes local configuration and generated artifacts:

```sh
podman build -t vibe-talk:v0 -f vibe-talk/Containerfile .
```

Run with everything from the environment — no configuration file in the image, no secret baked in:

```sh
podman run --rm --name vibe-talk -p 8080:8080 \
  -e VIBE_TALK_DISCORD_BOT_TOKEN='your-bot-token' \
  -e VIBE_TALK_READ_TOKEN='your-read-token' \
  -e VIBE_TALK_WRITE_TOKEN='your-write-token' \
  -e VIBE_TALK_CHANNELS='123456789012345678:lead team:rw,987654321098765432:build noise:ro' \
  vibe-talk:v0
```

Or with a mounted configuration file (`:ro,Z` keeps SELinux hosts happy):

```sh
podman run --rm --name vibe-talk -p 8080:8080 \
  -v ./vibe-talk.toml:/etc/vibe-talk/vibe-talk.toml:ro,Z \
  vibe-talk:v0
```

Behind a tunnel or a reverse proxy, publish to loopback only, so the container has no path in
except the thing you put in front of it:

```sh
podman run --rm --name vibe-talk -p 127.0.0.1:8080:8080 \
  -e VIBE_TALK_DISCORD_BOT_TOKEN='your-bot-token' \
  -e VIBE_TALK_READ_TOKEN='your-read-token' \
  -e VIBE_TALK_WRITE_TOKEN='your-write-token' \
  -e VIBE_TALK_CHANNELS='123456789012345678:lead team:rw' \
  vibe-talk:v0
```

The image runs as a non-root user and contains no configuration; a container started with no
credentials fails immediately rather than coming up with defaults.

**None of the commands above keep anything.** The image declares a volume at `/var/lib/vibe-talk`
and points `VIBE_TALK_STORAGE_PATH` into it, but a container run without a mount writes into its
own writable layer, which `podman rm` — and therefore every rebuild and every redeploy — destroys
without a word. Mount a host directory over it:

```sh
mkdir -p -m 700 ~/.local/share/vibe-talk
podman run --name vibe-talk -p 127.0.0.1:8080:8080 \
  -v ~/.local/share/vibe-talk:/var/lib/vibe-talk:Z \
  -e VIBE_TALK_DISCORD_BOT_TOKEN='your-bot-token' \
  -e VIBE_TALK_READ_TOKEN='your-read-token' \
  -e VIBE_TALK_WRITE_TOKEN='your-write-token' \
  -e VIBE_TALK_CHANNELS='123456789012345678:lead team:rw' \
  vibe-talk:v0
```

`scripts/run.sh` does this for you: it creates `$VIBE_TALK_DATA_DIR` (default
`${XDG_DATA_HOME:-$HOME/.local/share}/vibe-talk`) mode `0700`, mounts it, and reports it under
`--status`. See **Durable state** below for what ends up in there.

## The startup channel probe

At startup, as soon as the listener is bound, the server reads **one message from each configured
channel** in the background, and stops if it cannot. A provider's rate limit is waited out rather
than treated as a failure; see "A rate limit is waited out" below.

This exists because of a real failure. The server was configured, it started cleanly, it logged
its channels — and the bot had never been added to the channel. Nothing said so. The mistake
surfaced later as an empty result at first use, which reads exactly like a bug in this code.
That is a silent failure, and this project's rule is that an expected side effect which cannot
happen gets reported explicitly rather than skipped quietly.

**It only reads.** One message, per channel, with `limit=1`. It does **not** post, not even to a
channel configured `rw` — a startup check that wrote to your channel on every restart would be its
own bug. Nothing in `src/probe.rs` can reach the posting call, and a test asserts the in-memory
Discord recorded zero posts after a probe.

**It tells the causes apart**, because they have different fixes. Discord's numeric error codes,
not just the HTTP status, decide which message you get:

| What Discord says | What it means | What to do |
|---|---|---|
| 401 | The **bot token** is wrong, expired, or regenerated | Reset the token in the Developer Portal and update `VIBE_TALK_DISCORD_BOT_TOKEN`. This one is global, so the probe stops after the first channel instead of repeating itself. |
| 403, code `50001` (Missing Access) | The bot **cannot see this channel at all**: either it is not in the server, or it has no `View Channel` there | Re-run the OAuth2 invite for the right server; then, for a private channel, add the bot or its role in **Edit Channel → Permissions**. Discord does not distinguish these two, so the message names both. |
| 403, code `50013` (Missing Permissions) | The bot **can** see the channel but may not read its history | Grant **Read Message History** on that channel. The invite is fine; this is a per-channel override. |
| 404, code `10003` (Unknown Channel) | Wrong snowflake, or a channel this bot was never invited to | Re-copy the id (Developer Mode → right-click → Copy Channel ID); if the id is right, re-check the invite. |
| 429 that did not clear | Rate-limited beyond the client's own retry budget **and** the probe's wait budget, so readability was **not** established | The probe already waited as Discord asked, for up to `VIBE_TALK_STARTUP_PROBE_WAIT_SECONDS`; if it did not clear, something else is very likely sharing this bot token. See "A rate limit is waited out" below and "Discord rate limits". |
| no response | The process cannot reach `discord.com` | Check egress: DNS, outbound HTTPS, proxy. |
| success, but every message has **blank content** | Almost certainly **Message Content Intent** is off | Turn it on (Developer Portal → Bot → Privileged Gateway Intents) and restart. |

That last row is a **warning, not a refusal**, and deliberately so: a message can legitimately be
attachment- or embed-only, so refusing to start on it would be a false alarm the operator cannot
clear. It is the one misconfiguration Discord reports as a *success*, so it is called out by name
rather than left to be discovered as "the digest is empty".

**Failure is fatal.** The server names every channel that failed, says why, says what to do, and
exits non-zero. That is the same posture the configuration already takes toward two identical
tokens or a token under 24 characters: for a single-user tool, a start in a state you did not mean
is worse than a refusal. A rejected token, a missing channel and a missing permission stop it at
once, without waiting for anything.

**A rate limit is waited out** (`#718 vt-startup-probe-restart`). A deploy starts the new process
just after the old one spent the provider's read budget, so the probe's first read is often
refused with a rate limit (Slack's `ratelimited`, Discord's 429) that clears within seconds. That
says nothing about the configuration, and stopping on it only made the supervisor start the server
again, whose probe spent the budget again, so each deploy took longer than the last. Instead:

- The server **binds and serves first**, from the message cache, and probes in the background.
  The live poller, the relist and the history backfill wait for the probe, so they do not spend
  the same rate budget meanwhile, and do not start at all when it fails. Reads the page asks for
  are served as usual and are not held back.
- When the only failures in a round are rate limits, it **waits as the provider asks** (its
  `retry_after`), or, when the provider names no time, for a backoff that starts at 2 s, doubles
  each round up to 60 s, and is jittered into its upper half. Then it reads **only the channels
  that were limited** again. Each wait is a `WARN` line, `the startup channel probe was RATE
  LIMITED`, with `wait_seconds`, `budget_left_seconds` and `budget_seconds`. Slack's client gives
  up at the first rate limit during the probe, so the probe does all of the waiting; Discord's
  limiter waits inside each read first (up to its own 30 s), so with Discord the budget can be
  overrun by one round of those reads.
- While it waits, `GET /healthz` still answers 200 (it is liveness) but says `"status":
  "starting"` and `"startup_probe": "probe pending (rate limited, retry in 12s)"`, and
  `GET /readyz` answers **503** with the same body. Once the probe passes, both say `"status":
  "ok"` and `"startup_probe": "passed"`, and `/readyz` answers 200.
- The total is bounded: **five minutes** by default, counted from the probe's first read. Set it
  with `--startup-probe-wait SECONDS` or `VIBE_TALK_STARTUP_PROBE_WAIT_SECONDS` (the flag wins; `0`
  gives up at the first rate limit, as the server did before). A wait the provider names that
  would not fit in what is left is refused before it is taken. When the budget runs out, the server
  logs `startup channel probe GAVE UP`, prints the per-channel report on stderr, shuts down, and
  exits non-zero, naming the budget and how to raise it.

```sh
# give a busy provider ten minutes
VIBE_TALK_STARTUP_PROBE_WAIT_SECONDS=600 cargo run -- --config vibe-talk.toml
```

**Skipping it, for offline development:**

```sh
cargo run -- --config vibe-talk.toml --skip-startup-probe
# or
VIBE_TALK_SKIP_STARTUP_PROBE=1 cargo run -- --config vibe-talk.toml
```

The skip is logged as a warning on stdout *and* printed on stderr, naming which switch caused it.
An invisible skip would be the same silent start the probe was added to remove. (`0`, `false`, and
the empty string do not skip, so a container runtime that renders an unset variable as `""` cannot
turn the check off by accident.)

Note that `--fake-discord` does **not** skip the probe, and the in-memory Discord does not fake a
pass: it knows which channels it actually has, and answers anything else with Discord's own
404 / `Unknown Channel`. If the fake said yes to every channel, the probe would pass against it
unconditionally and the tests would prove nothing about the real client.

## Discord rate limits

Discord answers an over-quota request with **HTTP 429** and says precisely how long to wait: a
JSON body carrying `retry_after` in **fractional seconds** and a `global` flag, a rounded
`Retry-After` header, and the `X-RateLimit-*` family. This client reads that and obeys it. The
whole of it is `src/discord/ratelimit.rs`, and it is shared by the live HTTP client and by the
in-memory fake, so the engine the tests exercise is the engine production takes.

**A 429 is no longer a caller's problem.** It is waited out and the request retried, so a question
asked during a burst is answered a fraction of a second later instead of failing.

**The waiting is bounded, twice**: at most four attempts and at most thirty seconds of total
waiting per request, whichever comes first. A wait longer than the remaining budget is refused
*before* it is taken — parking a caller for a minute and then failing anyway is the worst of both.

**Running out is loud.** The budget is not a way of failing quietly: it produces
`DiscordError::RateLimited`, whose message names the rate limit, the route, how many attempts were
made, how long was actually spent waiting and what Discord still wants. It is never turned into an
empty channel or a generic upstream error.

**Global and per-route are different things and are kept apart.** A per-route 429 shuts one
bucket; a `global` one shuts the whole bot token, and every channel waits behind it. Filing a
global limit under the channel that happened to observe it would let the next channel spend a
request walking into the identical wall a millisecond later.

**A request that is certain to be rejected is not sent.** A 429, or a *successful* response whose
`X-RateLimit-Remaining` is `0`, closes that bucket until it resets; the next request on it waits
rather than being spent. Where Discord's `X-RateLimit-Bucket` says two routes share one bucket,
they share one gate.

**The poll loop's backoff and this are one mechanism at two scales, not two mechanisms.** The
client's wait is the inner, precise one Discord asked for; only a limit it could not clear reaches
`src/live.rs`, and that loop's per-channel doubling then waits *at least* as long as Discord's
outstanding request. The outer wait can be longer than Discord asked for, never shorter.

**All of this is tested against the in-memory fake, and only against the fake.** The fake can
return Discord's 429 with a `Retry-After` and can carry the bucket headers on a success, and the
tests measure the waits on a paused clock. The header names, the body field and the rounding
behaviour come from Discord's published documentation; none of it has met live Discord.

## Slack

The Slack provider reads and posts in Slack conversations — public and private channels, direct
messages, group messages — and in single threads, through a small fixed part of the Slack Web
API. Everything the app does with a Discord channel works with a Slack one: the main timeline,
the thread list, one thread, the flat view, posting and replying, adding a channel by pasting a
link, and the channel browser.

### Setting up a Slack app

1. At <https://api.slack.com/apps>, **Create New App → From scratch**, and pick the workspace.
2. Under **OAuth & Permissions**, add these scopes — as **Bot Token Scopes** for a bot token, or
   as **User Token Scopes** for a user token:

   ```text
   channels:history groups:history im:history mpim:history
   channels:read groups:read im:read mpim:read
   users:read chat:write
   ```

   `*:history` reads messages, `*:read` lets the channel browser and registration see
   conversations, `users:read` turns user ids into names, and `chat:write` posts. Leave out
   `chat:write` for a read-only deployment. Add `channels:write groups:write im:write mpim:write`
   as **User Token Scopes** only to [clear unread in Slack](#clearing-unread-in-slack).
3. **Install to Workspace** and copy the token.

**Group DMs are named by the people in them.** The channel browser lists a group DM as
`Group: Ada Lovelace, Grace Hopper`: its members' display names, leaving out you (`owner_user_id`)
and the account the token posts as, read with `conversations.members` and `users.info` and
remembered for an hour. Adding it from the browser keeps that name, so the channel picker, the
channel's header and speech say it too, and searching the browser for a person's name finds the
group DMs they are in. A member whose name cannot be read is shown by their member id; when no
member can be named, as without `users:read`, the group DM keeps the handles Slack names it by,
`Group: ada, grace, alan`. A group DM added before this keeps the name it was added with;
**Rename** in Settings changes it. (`#317 slack-group-dm-names`)

**Bot or user token.** A bot token (`xoxb-…`) posts as the app and reads only conversations the
app has been added to: `/invite @your-app` in each channel, and direct messages only with the
app itself. A user token (`xoxp-…`) reads what you can read and posts **as you**; set
`owner_user_id` to your own id, so your own messages are drawn as yours either way. Your id is
under your profile's **⋮ → Copy member ID**.

### Configuration

```toml
[[providers]]
key = "slack"
kind = "slack"
name = "Slack"                       # the name the app shows
api_base = "https://slack.com/api"   # the default; or a compatible bridge, below
token = "xoxb-…"                     # secret
owner_user_id = "U0123ABCD"          # your own Slack member id
request_timeout_seconds = 20
channel_registration = true          # accept Slack links in "Add channel"
registered_channels_writable = false # whether channels added that way may be posted to
channel_discovery = true             # offer the channel browser
live_poll_seconds = 30               # 0 is off; see "Live push"
upstream_clear = false               # offer "Clear unread in Slack" in Settings; user token only

[[channels]]
id = "C0123ABCD"
label = "team chat"
writable = true
provider = "slack"

[[channels]]
id = "C0123ABCD~1700000000.000100"   # one thread of that conversation
label = "release thread"
writable = false
provider = "slack"
```

**Channel ids.** A whole conversation is its Slack id: `C…` for a channel, `G…` for a private
one, `D…` for a direct message. A channel narrowed to **one thread** is
`{conversation}~{thread ts}`: its main view is that thread, root first, posts go into it, and it
offers no thread navigation of its own. "Add channel" accepts a conversation id, a link copied
from Slack (`https://<workspace>.slack.com/archives/C…`, or a message link `…/p1700000000000100`,
which adds that message's thread), or a web-client link (`https://app.slack.com/client/T…/C…`).
Adding creates nothing in Slack, so removing a channel from the app changes nothing there either.

**Who may post in a channel added in the app** (`#374 registered-writable-follows-policy`). While the
provider has `channel_registration` on, every conversation added in the app follows
`registered_channels_writable` as it is now: raise it and restart, and the channels added while it
was false may be posted to; lower it, and they are read only. A `[[channels]]` entry keeps its own
`writable` either way. With `channel_registration` off the provider has no policy for them: a
conversation registered while it was on is read only, as before, and one added by its id keeps
whether "Let this app post here" was ticked. Turning `channel_registration` on later brings every
conversation added in the app through that provider under the policy, one added by id while it was
off included, because the store does not record how a channel was added (`#356
provider-namespace-per-key` would). Nothing in the store changes; the policy is applied as
the list is read. Settings says, under the channel picker, why a channel is read only: the
configuration file, this policy, what was chosen when it was added, or a service no longer
configured to add channels (`write_source` on each channel in `GET /api/v1/client-config`:
`configuration`, `provider_policy`, `added` or `provider_gone`).

**Message ids.** Slack names a message by its `ts`, seconds and microseconds. vibe-talk orders,
pages and dates messages by Discord-style snowflakes, so a `ts` is encoded as one —
`((ms − 1420070400000) << 22) | (µs % 1000)` — which orders exactly as the `ts` does, carries its
millisecond, and decodes back exactly. A message from before 2015 cannot be encoded and is not
shown. A thread's id is its root's `ts`.

**Replies.** Slack has no reply pointer; its only reply is a thread reply. Replying to a message in
a whole conversation posts in that message's thread, starting one when it has none. Since any
message can head a thread, a message nobody has answered is given a thread of its own — its `ts`,
with no replies — as Slack itself writes one down at the first reply; that is what lets the app's
grey **Thread** start it, by posting with `thread_ts` set to the message's `ts`. Only user
mentions (`<@U…>`) in a posted message notify anyone: `<!here>`, `<!channel>` and the like are
escaped, as `@everyone` is suppressed on Discord.

**Reading a reply by its id.** `#319 slack-reply-by-id`. Slack's history holds no thread reply,
so a reply is found by its id only within its thread. Every listing says which thread a reply is in
— `thread_id` on the entries of the digest and the catch-up, `thread` on each message of
`/messages`, and `| thread <thread id>` on the voice tools' lines — and a read by id that is
given it reads the reply there, in one call. Given none, the read looks among the conversation's
own messages first, as before, and then in the thread the server already knows the reply to be in:
from the newest messages it holds (what the digest and the catch-up were drawn from), what it read aloud in the last half minute, a pin, or the bookmark. That costs one more call,
and an id no listing placed in a thread costs none: it is `unknown_message` after the one read of
history.

**What is shown.** Joins, leaves, topic changes and other system events are left out; ordinary,
bot, file-share, `/me` and thread-broadcast messages are kept. Slack's link, channel and
group-mention markup is rewritten into the markdown the rest of the app reads. A quote ends where
Slack ends it (`#322 slack-quote-lines`): a `>` quotes its own line and no other, so an answer
written straight under a quoted line is drawn under the quote, not in it, while a quote of several
lines that each start with `>` stays one quote, and `>>>` quotes the rest of the message.

**Mentions.** `#318 slack-mention-names`. A user mention stays `<@U…>` in the message's text, so a
reply that quotes it notifies the same person and what is posted is what was written; but it is
drawn as the person's name, `@Ada Lovelace`, said as "Ada Lovelace" rather than "a mention", and
shown to the voice agent beside the mention as `(mentions: <@U…> is Ada Lovelace)`. The name comes
from `users.info`, through the same cache as authors' names (an hour, a failure five minutes);
a read looks up at most 25 people not already known, best effort, and a later read names the
rest. A mention nobody can name is drawn as its id and said as "a mention", as before. A legacy
`<@U…|label>` is named the same way: its label is text the sender chose, not a name from the
user cache, so it is never shown, said or given to the voice agent as the name. A channel
mention Slack sends without its name, `<#C…>` or `<#C…|>`, is named from `conversations.info`
(at most ten channels a read, remembered for an hour) and shown as `#name`; a user group's
mention carries its handle and is shown as `@ops`. A pin keeps the text it was pinned with, and
draws its mentions by id.

**Emoji.** `#321 slack-emoji-shortcodes`. Slack sends every emoji in a message as its short name
between colons, and the app shows a standard one as the emoji itself — `:crab:` as 🦀,
`:wave::skin-tone-3:` as 👋🏼 — from the same table of Slack's names the reactions below use, so the
voice says the emoji rather than its name between two colons, and Copy text copies it. A workspace's
custom emoji stays `:name:`, as its reactions do. So does a shortcode inside code, and one touching a
letter or a digit, so a time such as `10:100:20` or an address such as `fe80::a:b` keeps its
characters. What you post is sent exactly as you wrote it, colons and all.

**Reactions.** `#312 slack-reactions`. Slack lists each message's reactions on every read of it,
as `reactions: [{name, count, users}]`, and the app shows them under the message in every view,
replies included, and on the messages and replies the live poll delivers. No scope beyond the
`*:history` ones above is needed.

* A **standard emoji** is shown as itself: Slack names a reaction by the emoji's short name —
  `+1`, `eyes`, `white_check_mark`, `+1::skin-tone-2` — and the server knows Slack's names, skin
  tones included, from the table its emoji picker uses (iamcal's emoji-data, 16.0.0; regenerated
  with `scripts/slack_emoji_names.py`). Any **other name** is a workspace's custom emoji, and shows
  as `:name:`, because drawing its image would mean fetching it from Slack.
* **Yours are marked** when `owner_user_id` is set and Slack lists that id among the reaction's
  `users`. Slack can cut that list short on a message many reacted to; a chip is then marked only
  if your id is among those it listed.
* **A missing `reactions` field is "not reported", not "none".** Slack leaves the field off a
  message nobody reacted to, and a bridge that cannot supply reactions leaves it off every message,
  and the two look the same. Such a message shows no chips, as before, and a copy of it that
  arrives on the live stream does not take away chips a read brought. A read is taken as it comes,
  so a message whose last reaction was removed in Slack shows none from its next read.
* **When they show.** A reaction reaches the page with the next read of its message: a refresh of
  Main or All, or opening its thread. A reaction on a reply changes nothing on its thread's root,
  so, like an edit to a reply, it shows at once in the thread but can take up to the fifteen
  minutes described under [Limits](#limits) to show in All. The live poll delivers a new message or
  reply with the reactions it already has; a reaction added afterwards comes with a read.

A compatible bridge passes `reactions` through as Slack sends it. One that omits the field shows no
reactions, exactly as before reactions were read.

**Edits.** `#320 slack-edited-mark`. Slack marks an edited message with `edited: {user, ts}` in
the same `conversations.history` and `conversations.replies` answers, so reading it costs no call: the
app shows **(edited)** after the message's time, with the edit's time in its tooltip, in every view
and on what the live poll delivers. An edit reaches the page as a reaction does, with the next read
of its message (see **When they show** above): an edit to a reply shows at once in its thread and can
take up to the fifteen minutes under [Limits](#limits) to show in All. A bridge that leaves `edited`
off shows no mark.

**Files.** `#313 slack-file-posts`. A message that shares files shows a line for each, after its
own words when it has any: a paperclip, the file's name, linked to the file's page in Slack, and its
kind as Slack names it — `📎 screenshot.png · PNG`. So a post that is only a pasted screenshot or an
uploaded log is no longer an empty row, in Main, All, a thread, the thread list (whose card names
the thread by its first file) and as it arrives live. The line is part of the message's text, so
the voice reads the name and kind (never the address), Copy text copies it, and search finds it.
vibe-talk never fetches a file, a thumbnail or a preview: the line is made from what the message
already says about its files. A name is shown exactly as written, Markdown characters and all; a
deleted file shows as "a deleted file"; a file whose link the message's words already hold is not
listed twice; past ten files the rest are counted on one more line.

### Limits

* **No native Slack socket.** vibe-talk opens no Events API or Socket Mode connection. By default,
  new messages arrive through the provider's `live_poll_seconds` authoritative history reads. A
  deployment with a separate Slack event stream can use it as a content-free change hint, waking
  that same cursor immediately while the interval remains its recovery path; see [Live
  push](#live-push). Each poll also brings the thread replies posted since the last one: see [Live
  thread replies](#live-thread-replies).
  When the hint source is a vendor CLI's tail command, make its user-token subscription explicit
  for the whole conversation. An ambient inbox tail depends on the token's existing inbox
  subscriptions and may produce no match; a channel-scoped subscription has this shape (the
  client's name and exact flags are the vendor's):

  ```sh
  vendor-cli conversation tail --channel-id=C0123ABCD --event-types=message.created \
    --catchup=oldest --quiet --output=json
  ```

  Such a stream may omit posts by other bots, edits, and deletes, so use it only as the hint
  command, never as the message source. A later hint makes the authoritative forward read collect any
  missed, newer creates — including bot posts — and periodic reconciliation covers a stretch with
  no emitted hint. Neither forward path detects an edit or deletion of an already-cursored
  message; change hints do not imply otherwise.
* **The newest messages include thread replies.** The read behind the voice tools' catch-up and
  `digest_channel`, `/messages`, and a lookup of a message by its description reads the
  conversation's newest messages from history, as before, and adds the replies the flat view holds
  for the threads rooted on them whose latest reply falls inside that stretch, at most 10 threads,
  the most recently active first, keeping the newest messages of them all. It shares the flat
  view's memory (below), so a thread whose root has not changed since it was last read costs no
  call, one with new replies one call (`conversations.replies` with `oldest=`), and one not yet read
  either way is read in full; a thread whose latest reply is older than the stretch costs nothing.
  An edit to a reply shows there within fifteen minutes, as in the flat view, and a reply in a
  thread rooted before the stretch is not among them. A thread whose replies cannot be read is left
  out of that read rather than failing it. A reachability probe still reads history alone, and so
  does the check of a channel's newest message when [clearing unread in
  Slack](#clearing-unread-in-slack) starts or **Mark read now** is pressed.
* **Read state.** What you have read is vibe-talk's own record, as on Discord, and there is no
  "Mark read in Slack" on a message. With `upstream_clear` on, Settings can clear a channel's unread
  state in Slack as vibe-talk receives its messages, but never a thread's; see [Clearing unread in
  Slack](#clearing-unread-in-slack).
* **Bounded reads.** A page Slack (or a bridge) returns may hold fewer messages than were asked
  for; reads follow the cursor and stop at a fixed page budget. A walk never skips a message to
  stay inside that budget: it returns a shorter page, or none, and the next read continues from
  where it stopped. The thread list scans the newest 10 pages of history and says so when it
  stopped there; the flat view includes the replies of every thread on its page, the newest 50 of
  each it reads upstream (a thread the message cache holds whole comes from there, entire), and
  says how many threads that bound left replies out of.
* **The flat view rereads only threads that moved.** A thread root reports its reply count and
  latest reply, so a flat read reuses the replies the server already holds for a thread whose
  root has not changed (no call), and reads only the newer replies of one that has (one call,
  `conversations.replies` with `oldest=`). A thread whose reply count fell or does not add up is
  read in full, and so is every thread not read in full for fifteen minutes. A full read is
  reused only when it agrees with its root — ending at the latest reply the root names, and
  counting, over the whole thread, as many replies as the root does — so a reply the server had
  not caught up with, one it had not yet dropped, or one posted while the read was under way, is
  read again on the next flat read rather than kept. The saving depends on the server reporting
  `latest_reply` on each root, and on the thread being short enough to count in one read (ten
  pages of replies): a root without `latest_reply`, or a longer thread, is read in full on every
  flat read, as before. An edit to a reply changes nothing on its root, so it can take
  up to those fifteen minutes to show in the flat view, pull-to-refresh included, counted from
  the edit. Opening the thread shows it at once, and the flat view's next read then rereads that
  thread and shows it too, at no extra call for the thread view; a flat read already under way
  when the thread was opened keeps nothing it read of that thread, since it may have read it
  before the edit. Two flat reads that overlap, from two devices or tabs say, are treated the
  same way: one that began before the other finished keeps nothing it read of a thread the
  other read, and drops what the other kept unless the two read that thread alike, so neither
  can take back an edit the other has already shown; at worst the next flat read rereads that
  thread. The root is trusted the other way too: a reply that the thread's replies
  already list, but its root in the channel's history does not yet count, shows in the flat view
  once the root counts it, or at that thread's next full read, within those fifteen minutes,
  where before every flat read showed it at once. Behind a bridge that keeps no cache of its own,
  only Slack itself can lag like that, so it should be brief; opening the thread shows the reply
  at once.
* **Reads by time.** `/count` (and the `count_messages` tool) since an instant, or over the last
  `hours`, reads only that window: `conversations.history` with `oldest` at its start, `latest`
  pinned when the count began, and `inclusive`, newest first, one call per page of messages the
  window holds, following Slack's cursor. A window with no end runs to Slack's now, not this
  host's: `latest` is pinned an hour past this host's clock, as every other read with no upper
  bound names one, so a host clock behind Slack's never cuts off the newest messages. The count
  is exact only when Slack answers `has_more: false`; the cap still stops it, and then says "at
  least". `/page` with `since` and `until` reads that span and nothing after it. A span with no
  end runs to now: a step forward from `since` still reads from there to now, as it always did,
  and when that is more than ten pages it narrows by time to the messages next to `since`; a step
  that returns messages answers `has_more: true` unless Slack proved the span ends. A step that
  comes back empty without that proof is carried on, up to three range reads in all. One that
  three range reads cannot carry past a run of system events (joins, say, which Slack lists and
  this server does not show) is answered by the read `/page` made before range reads, exactly as
  that read always answered it: it may answer an empty page with `has_more: false` and no
  `next_since`, so an empty step is not proof that the span is over. Asking for the same step
  again moves forward, because that read remembers how far it proved the span empty, until it
  reaches the first message after the run.
* **Lookups by id.** A message's id is its `ts`, so the messages speech preparation, a thread
  summary or a lookup of one message asks for are read a run of timestamps a call:
  `conversations.replies` (in a thread) or `conversations.history`, with `oldest` and `latest` a
  microsecond either side of the run and `inclusive`. Eight replies of a thread are one call where
  they were eight; ids more than a page apart are a call each, never more calls than ids. A
  message is reported gone only when a page that covered its `ts` did not have it; one Slack has
  but this server would not show there (a system event, say) is looked up as before.
* **Rate limits** are waited out within 30 seconds per request, honouring `Retry-After`; beyond
  that the request fails with a message that names the limit. An author's name never waits: it
  falls back to the user id.

### Live thread replies

`#307 slack-reply-live`. `conversations.history` lists no thread reply, so a poll that only walked
it forward never delivered one. With `live_poll_seconds` set, each poll of a whole conversation
instead reads the newest page of its history with no `oldest`: one call, the count of the forward
read it replaces, and it answers that read too whenever it reaches back to the last message
delivered. An interval with more new messages than that page holds is then walked forward from the
last one delivered, as before, so it costs that call as well. Every thread root on that page reports
its `reply_count` and `latest_reply`, and:

* **A thread whose root's `latest_reply` is no newer than the newest reply the poll has already
  delivered from it costs no call.** A root that names no `latest_reply` is read when its reply
  count changes.
* **A thread that moved costs one `conversations.replies` call**, with `oldest` at the newest reply
  already delivered, and its new replies go out on the live stream as messages in their thread: to
  the page, to the voice agent while a call is open, and into the window the voice tools' catch-up
  reads.
* **At most four threads are read in one poll.** The rest wait for the next poll, the longest
  waiting first, and so does a thread with more new replies than one call returns; they are read
  even after their root has left the newest page. A page the server cut short is never taken for
  the end of a thread: only `has_more: false` with the root's latest reply among what came back is.
  A read that brings new replies is followed by another on the next poll, however long the burst,
  whether or not the server says `has_more`. A read that brings none while more is to come (a
  thread's feed behind its root, a reply deleted since, a server that ignores `oldest` and answers
  the same first page every time) counts, and after three in a row the thread is taken as read to
  its root's latest reply. Running behind on replies, and catching up, is logged once each at INFO.
* **A read of a thread that fails is made again on a later poll**, from the same place, so a
  failure loses no reply. The poll reads no further thread after it, so an outage costs one call a
  poll, and a thread whose last read failed waits behind every thread whose last read did not, so
  one thread that keeps failing holds up no other: theirs are read first, and threads that all keep
  failing take turns. Slack answers a failure on its side (`internal_error`, `request_timeout`, ...)
  as HTTP 200 with `ok: false`, exactly as it answers a refusal, and a bridge answers a command that
  failed or timed out the same way, so every failure is retried. A thread is given up, with a
  warning, only when its reads fail three times in a row other than for a moment (a lost
  connection, a rate limit, a 5xx), or twenty times in a row for any reason (a bridge whose command
  fails on one thread's content may answer every read of it with a 5xx); the replies those reads
  missed show when the thread or the flat view is read. An answer that the thread is gone (`404`,
  `thread_not_found`) is treated the same way, since a bridge may give it for a command that failed
  for another reason: the thread keeps its place, so no reply already delivered goes out again.

So a quiet poll costs one call, as before, and a poll after replies in N threads costs
1 + min(N, 4). The first poll after a start notes where each thread stands and delivers nothing, as
it does for every message. A reply also sent to the channel arrives once, from history.

What it does not do:

* **Edits and deletions.** A changed or deleted reply moves nothing on its root, so the poll does not
  see it; it shows when the thread, the flat view or the newest messages are read again.
* **Threads rooted before the newest page.** A reply in a thread whose root is further back than
  that page (200 messages, or fewer when a bridge caps the page, 20 for the bridge this was built
  against) is not polled, as in the flat view: open the thread, or read All, to read it.
* **Clearing unread in Slack.** A reply delivered this way is not offered for clearing (below): it
  was read out of step with the conversation's own messages, so a clear through it could mark read a
  message vibe-talk had not received yet. The next message of the conversation's own is offered as
  ever, and the check of a channel's newest message when clearing starts or **Mark read now** is
  pressed reads only the conversation's own messages, never a reply.

A channel narrowed to one thread is polled as before: its forward read is the thread, replies
included.

### Clearing unread in Slack

`#258 slack-clear-unread`. vibe-talk mostly reads channels where coding agents post updates, and in
Slack's own client those updates bury the messages from people. With `upstream_clear = true` on the
Slack provider (off by default), Settings offers **Clear unread in Slack** for each of its channels:
the per-channel off, dry run or on switch, its timing, retries, log lines and undo described under
[Local read state is ours; upstream read state is an optional provider
capability](#local-read-state-is-ours-upstream-read-state-is-an-optional-provider-capability). This
is what one push does at Slack:

* **It reads the cursor first.** `conversations.info` reports `last_read`, the account's read cursor
  in the conversation. A message at or before it is reported as already read and nothing is
  written; a newer one is marked with `conversations.mark` at exactly that message's `ts`. A dry run
  only reads.
* **Never backwards.** Slack moves the cursor wherever it is told, backwards too, so that comparison
  is the guard. A conversation whose `last_read` Slack (or a bridge) does not report is refused
  rather than marked blind, and so is one the account is not a member of.
* **Thread replies stay unread in Slack; only the channel is cleared.** A thread you follow keeps a
  read cursor of its own, which `conversations.mark` does not move, and no Web API method open to an
  OAuth token moves it: the one that does, `subscriptions.thread.mark`, is limited to the browser's
  own session tokens. So replies inside threads stay unread in Slack's Threads view, and a channel
  narrowed to one thread (`C…~ts`) is refused outright, because marking its conversation would also
  clear messages vibe-talk never received.
* **Reading and marking are two calls.** Slack has no compare-and-set. If you read further in Slack
  in the second or two between them, the mark moves your cursor back to the message vibe-talk
  pushed, and what you read in that moment shows as unread again. It heals by itself: every message
  vibe-talk receives in the channel is pushed in its turn, so the next push marks those messages
  read again. Re-reading after the mark would not help, because a re-read cannot tell that move from
  the push's own.
* **A refusal stops it for the channel.** `unknown_method` (a bridge without `conversations.mark`),
  `missing_scope`, `not_in_channel`, `not_allowed_token_type`, `channel_not_found`,
  `restricted_action` and the other permission errors stop pushes for that channel until the setting
  is saved again, and Settings says why. Anything else, a rate limit included, is retried with the
  usual growing wait; a rate limit is never waited out inside a push, so it cannot hold up the other
  channels.
* **A user token.** It moves the token's own cursor: with a user token that is yours, and it needs
  `channels:write`, `groups:write`, `im:write` or `mpim:write` by the conversation's kind. With a bot
  token it would move the bot's cursor, which nobody sees.
* **Instants.** The log line's and Settings' `previous` and `target` are RFC 3339 instants with
  microseconds, the same instant as Slack's `ts`: `2026-10-02T23:27:54.800199Z` is
  `1790983674.800199`, which is what a manual undo in Slack's tools needs.

### A compatible bridge

`api_base` may point at anything that implements exactly these Web API methods, as form-encoded
`POST {api_base}/{method}` with `Authorization: Bearer <token>`, answering Slack's JSON:

| Method | Parameters used |
|---|---|
| `auth.test` | — |
| `conversations.info` | `channel`; with `upstream_clear` on, its `channel` must carry `last_read`; also asked for the `name` of a channel a message mentions without one |
| `conversations.history` | `channel`, `limit`, `cursor`, `oldest`, `latest`, `inclusive`; with `live_poll_seconds` set, each poll reads the newest page with no `oldest`, and a thread's new replies arrive live only when its root there carries `thread_ts` and `reply_count`, and its thread is read when the root's `latest_reply` moves (or, for a root that names none, when its count changes); see [Live thread replies](#live-thread-replies) |
| `conversations.replies` | `channel`, `ts`, `limit`, `cursor`, `oldest`, `latest`, `inclusive`; with `live_poll_seconds` set, also read by each poll for at most four threads whose root moved, with `oldest` at the newest reply already delivered |
| `chat.postMessage` | `channel`, `text`, `thread_ts` |
| `users.info` | `user`; for authors, the people messages mention, and group DM members |
| `users.conversations` | `types`, `limit`, `cursor`, `exclude_archived` |
| `conversations.mark` | `channel`, `ts`; called only with `upstream_clear` on, and answering `{ok:true}` |
| `conversations.members` | `channel`, `limit`, `cursor`; called by the channel browser for each group DM, to name it by its members; a bridge without it leaves group DMs named by their handles |
| `files.info` | `file`; only on an authorised shared-file request, to prove the named whole conversation is among the file's shares before `url_private_download` is fetched once (bounded, in-memory cache); a bridge without it refuses file downloads |

A bridge may cap any page below the `limit` asked for, as long as `has_more` and
`response_metadata.next_cursor` say so.

A message's `files` array is read for each file's `name` (else `title`), its kind (`pretty_type`,
else `filetype`, else `mimetype`) and its `permalink`, linked only when it is an `http(s)` address.
None of them is required: a bridge that sends only `{"id": …, "name": …}` gets the name, and one
with no name at all gets "a file". Nothing else of a file is read while reading messages, and no file is fetched then; only an
authorised shared-file request reads `files.info` and the proven file, as the table says.

## Checking a deployment

One command, against a running server, local or public:

```sh
scripts/verify-deployment.sh --url http://127.0.0.1:8080 --channel <your-channel-snowflake>
```

It takes the tokens from `$VIBE_TALK_READ_TOKEN` / `$VIBE_TALK_WRITE_TOKEN`, or from
`--read-token` / `--write-token`. Because it takes the base URL as an argument, the **same** checks
run against `http://127.0.0.1:8080` right after `podman run` and against
`https://<your-public-hostname>` once whatever fronts it is up — if the second disagrees with the
first, your ingress changed something.

What it asserts, in this order:

| # | Check |
|---|---|
| 0 | `GET /healthz` answers — nothing below means anything otherwise |
| 1 | unauthenticated `POST /mcp` → **401**, and the body names no tool, channel, service, or protocol revision; `GET /mcp` → **405** |
| 2 | read token `tools/list` succeeds, offers the four read tools, and **does not contain `post_reply`** |
| 3 | read token calling `post_reply` by name → **HTTP 403**, JSON-RPC **-32001** |
| 4 | a channel outside the allowlist → refused with `unknown_channel` |
| 5 | read token `digest_channel` → your **real messages**, non-empty |
| 6 | write token `post_reply` → with "Ask me before the voice agent sends" on (read first from `GET /api/v1/voice-settings`), **NOT SENT**, a proposal, which the script then confirms over `/api/v1/post-proposals/commit`, as the voice page's Send does; with it off, **SENT**, posted at once, and the script says loudly that direct sends are on |
| 7 | the confirmed message is **read back out of Discord** |

It exits non-zero on the **first** failure and names the check that failed; there is no partial
pass and no check that can silently no-op. Failures carry the likely cause — an empty digest, for
instance, points at the Message Content Intent rather than just reporting an empty string.

`--skip-post` drops checks 6 and 7, which are the ones that put a real message in a real channel.
Using it means the half of the system that speaks in your name is untested.

The script is not shipped untried: the vibe-talk CI workflow runs it against the built container
on every push, and then runs it three more times in conditions where it **must** fail (a channel
outside the allowlist, a read-only channel, a wrong token) and fails the build if any of those
passes. A check that cannot go red certifies nothing.

If you would rather do it by hand, the two calls that matter most are:

```sh
# 401, and the body says nothing useful
curl -s -o /dev/null -w '%{http_code}\n' -X POST localhost:8080/mcp \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'

# the read token's tool list — post_reply must NOT be in it
curl -s -X POST localhost:8080/mcp \
  -H "authorization: Bearer $VIBE_TALK_READ_TOKEN" \
  -H 'content-type: application/json' -H 'accept: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

## Surviving a reboot

`scripts/run.sh` launches the container with restart policy `on-failure:5`, which is a policy
about the container *crashing*, not about the machine *rebooting*: `podman-restart.service`
restores only containers whose policy is literally `always`, and on this host it is disabled
anyway. So a hand-started container does not come back after a reboot. On 2026-09-23 that is
exactly what happened — the tunnel unit came back, its origin did not, and the public hostname
served **502 for eighteen hours**: a live tunnel in front of a dead origin.

The fix is a systemd **user** unit that starts the container run.sh already deployed. It builds
nothing and creates nothing, so enabling it cannot change the deployed build.

`~/.config/systemd/user/vibe-talk.service`:

```ini
[Unit]
Description=vibe-talk web app origin
Documentation=https://github.com/rrnewton/agent-utils/blob/main/vibe-talk/README.md
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStartPre=/usr/bin/podman container exists vibe-talk
ExecStart=/usr/bin/podman start --attach vibe-talk
ExecStop=/usr/bin/podman stop --time=10 vibe-talk
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now vibe-talk.service
```

**Linger is the half that is easy to miss.** A user unit does not start at boot unless the user
lingers; without it you have built something that looks fixed and is not. Check, and enable it if
it is off:

```sh
loginctl show-user "$USER" -p Linger      # must print Linger=yes
loginctl enable-linger "$USER"
```

`ExecStartPre` fails loudly when the container has been removed, rather than leaving the unit
"running" in front of nothing. Recreate it with `scripts/run.sh`, then
`systemctl --user restart vibe-talk` so systemd, not your shell, owns the process again — a
redeploy replaces the container out from under the unit.

**Prove it rather than asserting it**, and prove it through the *public* hostname: a local 200
says the process started, which is never what was broken.

```sh
systemctl --user stop  vibe-talk    # then the public URL must go 502
systemctl --user start vibe-talk    # then it must come back 200
```

Rebooting is not the test. The stop/start pair is the control that actually discriminates.

## Asking the server what is wrong

`GET /api/v1/diagnostics`, **read scope**, `Cache-Control: no-store`. It re-runs, on demand, the
checks this server otherwise only runs once at startup, and hands them back **structured** instead
of only printing them to a console you have to still have open from the last restart.

**It always answers HTTP 200.** The report *is* the answer, so a failing check is not an HTTP
error — a 500 here would be indistinguishable from the server being broken in some other way, and
the one thing this route exists to do is tell those apart.

```jsonc
{
  "ok": false,
  "checks": [
    {
      "id": "discord.channel",
      "title": "Discord channel: lead team",  // the label YOU wrote, so you recognise the row
      "subject": "123456789012345678",        // which one, when there is more than one; else null
      "status": "fail",                       // pass | warn | fail
      "summary": "…",                         // the headline, from the shared probe vocabulary
      "detail": "…",       // the evidence: an account name, the vendor's own error body
      "remedy": "…",       // what to do about it; null only when there is nothing to do
      "unconfigured": false // nothing was called, because a setting is absent
    }
  ],
  "passed": 4, "failed": 1, "warned": 1,
  "budget_seconds": 20,
  "took_ms": 812,
  // Only when a bridge has recent_view_shadow on: one row per channel it serves, counts since
  // this process started. See "A bridge's recent read through Flat".
  "recent_view_shadow": [
    { "channel_id": "123456789012345678", "reads": 40, "skipped": 2, "failed": 0,
      "compared": 40, "stale": 1, "raced": 1, "mismatched": 1, "id_mismatches": 1,
      "hash_mismatches": 0 }
  ],
  "upstream": { … },  // how long each provider has taken; see "How long upstream takes" below
  // Only with a [message_cache] table: whether a cache is open, what it holds and its writer has
  // done (drops, batch p50/p99), each provider's standing, and, per consumer, what its shadow
  // counted it would have served. Numbers and provider keys; never a channel id, a message id
  // or text. One `info` line an hour carries the same figures.
  "message_cache": { … }
}
```

`unconfigured` is kept apart from an ordinary failure on purpose: "the vendor said no" and "you
never gave us a key" are the same red row in a list and are fixed completely differently.

The checks:

| `id` | What it establishes |
|---|---|
| `discord.token` | Discord accepted the bot token, and who it says the bot is |
| `discord.channel` | **one per configured channel** — readable, or why not |
| `discord.heads` | **only for a provider that reads channel heads natively** (Discord itself, a bridge with `head_reads`): its head read answers, in one call, and how many heads vouch for edits and deletes; absent, with no call made, for every other provider |
| `slack.token`, `slack.channel`, `slack.heads` | the same three, for a Slack provider; the token's owner is named by display name, and by handle only when Slack gives none |
| `elevenlabs.api_key` | the key was accepted, and which account/workspace it reached |
| `elevenlabs.agent` | the configured agent exists and reports a voice |
| `elevenlabs.voice` | a voice resolves — configured explicitly, or borrowed from the agent |
| `storage` | the store can be written to, or the named reason it cannot |

**A chat provider's checks are named for its kind** (`#325 provider-diagnostics-ids`): `discord.`
for Discord and every Discord-protocol bridge, whatever its name, and `slack.` for Slack, so a
deployment with both reports each under its own. A Slack deployment's checks were reported under
the `discord.` ids until then; nothing in this repository read those ids for a Slack provider, so
they are not kept as aliases. With several providers, each provider's token check names its key as
its `subject`.

`discord.channel` carries **the same five distinguishable causes the startup probe already tells
apart**, because they have five different fixes: no OAuth2 invite; a per-channel permission
missing; a mistyped snowflake; a bad token; and the Message Content Intent toggle, which produces
no error at all and reads as an empty channel. See **The startup channel probe** above for the
full taxonomy — this route serves that same classification over HTTP rather than only into stdout.

Four properties are the point of it:

* **Every failing check carries a `remedy`** saying what to do next. That is the whole reason this
  exists: it replaces "unavailable" — a word that tells a reader nothing they can act on — with a
  sentence naming the setting, the toggle, or the permission.
* **It never contains a credential.** Every string in the report goes through the same redaction
  the vendor error paths use, against every secret the deployment holds. A vendor is free to quote
  a key back inside its own error text, and this route reports vendor error text.
* **It makes live vendor calls, so it is bounded.** Each check has its own time budget and the
  whole report has an overall deadline (`budget_seconds`). A vendor that does not answer is a
  **failed check with a reason**, never a hung request.
* **Read scope, not write.** It reads configuration state and pokes vendors; it changes nothing.

**Honesty note.** The ElevenLabs and Discord halves of this have been exercised **only against
in-memory fakes, never against live Discord or live ElevenLabs.** The classification is the same
code path the startup probe uses, which is itself in the same position — see **Known gaps**.

### How long upstream takes

The report also carries an `upstream` section: how long each chat provider has taken to answer
since this process started, and how big the messages it sent back were. It is not a check and never
fails. It is there so a slow page can be traced to the provider or ruled out, and so the size of a
message cache can be worked out from real messages rather than guessed (`#208 persistent-cache`).

```jsonc
"upstream": {
  "since": "2026-10-13T07:00:00Z",   // when this process started counting
  "seconds": 5400,
  "providers": [
    {
      "provider": "slack", "name": "Slack",   // the key from the configuration, and its name
      "operations": [                         // one row per operation and outcome
        { "name": "fetch_recent", "outcome": "ok", "count": 41, "rows": 2050, "calls": 43,
          "mean_ms": 910.4, "p50_ms": 812.5, "p90_ms": 1937.5, "p99_ms": 3875, "max_ms": 4102,
          "octaves_ms": [[256, 3], [512, 22], [1024, 14], [2048, 2]] },
        { "name": "fetch_range", "outcome": "ok", "count": 2, "rows": 300, "calls": 16, "…": "…" }
      ],
      "shim_calls": [                         // one row per Web API method and outcome
        { "name": "conversations.history", "outcome": "rate_limited", "count": 2, "…": "…" }
      ],
      "reasons": [                            // reads per operation and the reason they were made for
        { "name": "fetch_timeline", "reason": "poll", "count": 30 },
        { "name": "fetch_timeline", "reason": "naming", "count": 12 }
      ],
      "content_bytes": { "messages": 2050, "total": 553500, "mean": 270, "p50": 140,
                         "p90": 610, "p99": 2900, "max": 11800, "octaves": [[0, 12], [1, 3]] },
      "reads": { "fetch_range": "native", "fetch_messages": "native",   // which bulk reads it
                 "channel_heads": "emulated", "heads_cover_edits": false, // answers itself
                 "fetch_recent_many": "emulated", "fetch_threads": "native", "page_rows": 20 }
    }
  ]
}
```

* **Operations** are the provider-neutral reads and posts the rest of the server asks for
  (`fetch_timeline`, `fetch_recent`, `post_message`, …). The page, the digest and the voice
  catch-up read a channel's newest messages as `fetch_recent_dated`, the same read with the
  provider's `as_of` (see "A bridge's recent read through Flat"); a few smaller reads, such as the
  live poll's first, still count as `fetch_recent`. A provider that reads a channel by time
  itself (Slack) counts `/page` through a span and `/count` since an instant as `fetch_range`;
  on any other those reads are one `fetch_page` each, and count as that, as they always did.
  Likewise a provider that looks several messages up by id itself counts one such lookup (speech
  preparation of a thread, a thread summary's parts, a message by id) as `fetch_messages`; on any
  other it is the reads it was always made of, one `fetch_thread_message` per message or the
  recent window, counted as those. A provider that reads the newest message of several channels
  itself counts that as one `channel_heads` per call; on any other a head is a one-message
  `fetch_recent` per channel, counted as that. Likewise a provider that reads the newest messages
  of several channels together itself counts one `fetch_recent_many` per call, its rows every
  message it returned; on any other that read is one `fetch_recent_dated` per channel, counted as
  that. And a provider that reads several threads of a channel itself counts one `fetch_threads`
  per call, its rows every message it returned; on any other that read is one thread view
  `fetch_timeline` per thread, counted as that.
  Operations are timed around each provider's
  own client, so the live poller and this report's own token check count as well as the page and
  the voice agent. Questions a provider answers from memory, such as whether it supports threads,
  are not counted. `rows` is what the operations returned, in total.
* **`calls`** on an operation row is how many HTTP requests those operations sent upstream, in
  total: Slack Web API calls, Discord requests, or requests to a compatible bridge, each one sent
  again after a rate limit included (remote-ops-audit §4.1). It is what an operation cost the far
  end, and it is how a native bulk read is told from its emulation: a native one is one operation
  of a few calls (`channel_heads` of ten Discord channels on one server, `count: 1, calls: 1`; a
  Slack `fetch_range` over 150 messages, `count: 1, calls: 8`), where the trait's default is many
  operations of a call or more each (ten `fetch_recent`, `count: 10, calls: 10`). An operation the
  caller abandoned keeps the calls it had already sent. A request a provider's client sends
  outside every operation is on no row (Slack's shim calls still list it).
* **`reads`** says which of the bulk reads (see [Bulk and time-range reads](#bulk-and-time-range-reads))
  the provider answers itself, `native`, and which the trait's default answers with the reads it
  is made of, `emulated`, keyed by the operation a native one is timed as; `heads_cover_edits`
  says whether its heads vouch for edits and deletes as well as additions, and `page_rows` how many
  rows one of its upstream calls returns. An emulated read never shows under its own name: its
  reads are timed as themselves (an emulated `fetch_range` is a `fetch_page`, an emulated
  `channel_heads` a `fetch_recent` per channel, and so on, as above). It is the provider's answer
  for its first channel, from memory, so working it out asks nothing upstream; it is absent for a
  provider with no channel.
* **Shim calls** are the HTTP requests the Slack client sends, by Web API method. One operation can
  be several: a flat read is about eleven, and each author lookup is one more. A request answered
  with a 429 and then sent again counts twice, as the far end's own log counts it (a compatible
  bridge's, for example), so the two can be compared hour by hour. The time here runs from sending
  the request to reading the whole answer, so it includes the network both ways. Other providers
  leave this list empty.
* **Reasons** say why each read was made (`remote-ops-audit`, `src/read_reason.rs`), counted when it
  is asked. The page names each of its timeline and recent-window reads (`/timeline`, `/page`)
  in `reason=`: `enter` (opening a channel or a view), `poll`, `live` (after a live
  message), `mutation` (after a live edit or deletion, or the reader's own change: a Done undone,
  the noise rules), `visible` (the page shown again), `reset` and `replay` (the live stream), `pull`
  (pull to refresh, at either end), `expired` (a forward cursor the server could not continue),
  `older` (a step back), `search` (a step back the search took), `counts` (All read behind Main for
  unread replies), `reply-place`, `place` (All read to put into their threads the messages the live
  stream delivered without a thread record), `threads` (the thread list's newest page, read for
  "Older threads…" when no cursor is known yet) and `side` (the right column's thread or list of
  threads, read beside Main). The server names its own: `naming` (a thread read to name it), `recent` (a
  voice catch-up's window), `probe`, `summary-window`, `speech`, `shadow` (the recent-view check),
  `tool` (an MCP tool call), `reply-mark` (whether a reply's provider read mark would clear more
  than the channel), `relist` (a channel's newest page and active threads read again for edits and
  deletions a provider's event stream never carries) and `backfill` (older history walked to fill
  the message cache). A bulk read (see
  [Bulk and time-range reads](#bulk-and-time-range-reads)) carries the reason of the reads it
  stands in for, native or emulated: a catch-up's head read and its read of several channels are
  `recent`, the head read checked beside the probe is `probe`, and speech preparation's lookup by
  id is `speech`. The live poller's reads, its head read included, are `live-poll` (`#614
  timeline-read-failures`; they used to be `untagged`). A post, with the read it makes first of the
  thread it goes into, is `write` (`#699 vt-send-priority`; it used to be `untagged`). A word the
  page does not send is `other`; a read nobody gave a reason for is `untagged`. **Mostly attribution:** what
  a caller may see is never decided by the reason. What is: Slack's shared budget places a read
  by it, `backfill` gives up at the first rate limit, and with serving on the page's `side` and
  `counts` reads give up at the first rate limit and fail fast, and a `side` read of a live-fed
  thread list may be answered from the message cache
  ([The message cache](#the-message-cache), `#614`).
* **Outcomes** are `ok`, `transport`, `rate_limited`, `unauthorized` (401), `forbidden` (403),
  `not_found` (404), `client_error` (another 4xx), `server_error` (5xx), `unexpected_status`,
  `shape` (an answer this server could not read), `refused` (this server said no before asking),
  `cursor_expired`, and `abandoned`: the caller stopped waiting, so the time is how long it waited.
* **Percentiles are read off a histogram** of powers of two from 1 ms to 128 s, each split into
  eight steps, so a percentile is within about 6 % of the true value. `octaves_ms` counts per power
  of two: `[512, 22]` is 22 that took at least 512 ms and under 1024 ms, and `0` means under 1 ms.
* **`content_bytes`** counts the UTF-8 bytes of each message's text, for every message a read
  returned, in powers of two from 1 byte to 1 MiB (`0` is an empty message). A message read twice
  counts twice.
* **Memory only.** A restart starts from zero.

**No channel text.** The section names a provider by its key and display name, which the checks
above already show, and an operation or method by its name in this server's code. Everything else
is a number: no channel, no message id, no author, no text.

**Every hour, one `info` line per provider** gives the same figures for that hour alone, starting an
hour after the server starts. Its target is `vibe_talk::upstream_profile`:

```text
INFO vibe_talk::upstream_profile: upstream timings for the last hour provider="slack" seconds=3600 operations=88 operations_failed=1 operation_calls=402 operation_timings="fetch_recent ok n=60 calls=62 p50_ms=812.5 p90_ms=1937.5 max_ms=4102; fetch_recent transport n=1 calls=1 p50_ms=10000 p90_ms=10000 max_ms=10000; …" shim_calls=402 shim_calls_failed=2 shim_call_timings="conversations.history ok n=300 p50_ms=687.5 p90_ms=1437.5 max_ms=3010; …" reasons="fetch_recent_dated poll=50 recent=10; …" content_messages=1900 content_bytes_p50=140 content_bytes_p90=610 content_bytes_max=11800
```

## Summaries

**The problem.** The messages this project exists for are long, and threads pile up faster than
anyone reads them. On a phone, and above all by ear, you need one line per long message and, for
each thread, a short name you can find it by and one sentence on where it stands.

**What you get.** With a summariser configured, a long message (over `summaries.threshold_chars`)
can be collapsed to one plain sentence, and every thread in the thread list gets a **display name**
such as `runner-wedged` — chosen once and then kept, even as the thread drifts, so you always find
it under the name you first learned — and a **sentence** that is refreshed as the thread grows, at
1, 2, 4 and 8 messages and then every 10. The sentence is terse (`#541 thread-summary-concise`): a
fragment rather than "The team is …", saying what the name does not. A sentence written before that
advice stands until the thread's next refresh.

**What it depends on.** A model provider you can reach over HTTPS: the Anthropic API, Google
Vertex, or a gateway that speaks the Vertex path. Nothing else — no SDK, no plugin, no agent
framework. The default model is `claude-haiku-4-5`, a small fast model whose name is valid on both.

### Choosing the summariser

* **`[summaries.llm]` present** — summaries and thread names come from **one plain HTTP call
  apiece**: a Messages API call by default, or an AI-gateway call when the section says
  `backend = "meta_gateway"` (see below). This is the recommended setup.
* **absent** — summaries come from the ElevenLabs conversational agent in `[elevenlabs]`, and
  threads are not named. Without ElevenLabs credentials either, every summary fails visibly
  (a red row, `503 summarizer_not_configured`) rather than falling back to truncation.

The startup log names the summariser, its backend or dialect and the model, never a credential.

### Dedicated server sign-ins (Codex and Claude warm sessions)

When using `codex_session` or `claude_session` (alone or inside `[[summaries.llm.backends]]`),
signing the server in is an explicit setup step. Give the server its **own** dedicated credential
directories (`~/.config/vibe-talk/creds/codex` and `~/.config/vibe-talk/creds/claude`) and never
copy or bind-mount the host coding agents' `~/.codex` or `~/.claude` logins:

- **Rotating OAuth refresh tokens:** a token renewed by the server invalidates the copy held by
  your coding agents (and vice versa), breaking whichever side refreshes second.
- **Least privilege:** the server only needs the narrow summary/Discuss login, not agent session
  histories, workspace settings, or other host credentials.

Check provider status and sign in headless (no browser required on the server host):

```bash
vibe-talk status            # exits 1 if any configured provider is not signed in
vibe-talk login codex       # headless device auth into ~/.config/vibe-talk/creds/codex
vibe-talk login claude      # prints OAuth URL and prompts for paste-back code
```

Because the container bind-mounts those credential directories `:rw,Z`, a new sign-in takes effect
without restarting the server.

### Google Gemini API (`gemini_api`)

```toml
[summaries.llm]
backend = "gemini_api"
api_key_file = "/run/secrets/gemini-api-key"   # the key alone, read at call time
# model = "gemini-2.5-flash-lite"              # default (cheapest Gemini model; configurable)
```

Sent as `POST https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent`
with `x-goog-api-key` and **no `tools` or `toolConfig` fields** (tool-free by construction).
**Privacy warning:** under Google's Gemini API Additional Terms of Service
(`https://ai.google.dev/gemini-api/terms`, Unpaid Services), free-tier prompts and responses may
be used to improve Google products and read by human reviewers (*"Do not submit sensitive,
confidential, or personal information to the Unpaid Services."*). Only use a **Paid-tier** API
key (with Cloud Billing linked) for private chats.

### The Anthropic API

```toml
[summaries.llm]
dialect = "anthropic"
api_key_file = "/run/secrets/anthropic-api-key"   # the key alone, in a file only this server can read
# model = "claude-haiku-4-5"                       # the default
```

Sent as `POST https://api.anthropic.com/v1/messages` with `x-api-key` and
`anthropic-version: 2023-06-01`.

### Google Vertex

```toml
[summaries.llm]
dialect = "vertex"
project = "my-gcp-project"
region = "global"                                  # or a region such as "us-east5"
bearer_token_command = ["gcloud", "auth", "print-access-token"]   # run without a shell
# bearer_token_file = "/run/secrets/vertex-token"  # instead: a token some other process refreshes
```

Sent as `POST https://aiplatform.googleapis.com/v1/projects/{project}/locations/{region}/publishers/anthropic/models/{model}:rawPredict`
(or `https://{region}-aiplatform.googleapis.com/v1/...` for a named region), with the model in the
URL and `"anthropic_version": "vertex-2023-10-16"` in the body. A command's token is reused for five
minutes and dropped early on a 401. **No `x-api-key` is sent on this dialect** unless you set
`api_key_file` here yourself.

### A gateway that speaks the Vertex path

Some organisations put models behind an HTTPS gateway that serves the Vertex path and
authenticates callers by **client certificate**:

```toml
[summaries.llm]
dialect = "vertex"
base_url = "https://models.gateway.example/v1"
project = "my-project"
region = "global"
client_identity_file = "/path/to/identity.pem"     # certificate chain + private key (PKCS#8, RSA or SEC1)
ca_bundle_file = "/path/to/private-root.pem"       # only if the gateway chains to a private root

[summaries.llm.extra_headers]
x-client-name = "vibe-talk"                    # only if the gateway asks callers to identify themselves
```

The identity file is **re-read whenever its modification time changes**, so a short-lived
certificate rotated on disk is picked up without a restart. The CA bundle is added to the bundled
public roots, never instead of them. A gateway's plain-text error, and its error-code header, are
reported in the failure.

### An AI gateway that speaks chat completions

Some organisations put models behind an HTTPS gateway that serves an OpenAI-compatible
chat-completions path and authenticates callers by **client certificate** alone — no API key, no
bearer token. Name it with `backend` (`#1027 vibe-talk-spark-summarizer`):

```toml
[summaries.llm]
backend = "meta_gateway"
base_url = "https://models.gateway.example/v1"     # required: no gateway address is built in
model = "my-gateway-model"                         # required: no model name is built in either
client_identity_file = "/path/to/identity.pem"     # certificate chain + private key; required
ca_bundle_file = "/path/to/private-root.pem"       # only if the gateway chains to a private root
# reasoning_effort = "low"                         # the default; minimal|low|medium|high|xhigh|max|off
# max_tokens = 2048                                # this backend's default; reasoning spends it too

[summaries.llm.extra_headers]
x-client-name = "vibe-talk"                    # only if the gateway asks callers to identify themselves
```

Sent as `POST {base_url}/chat/completions` with a system turn and one user turn, the configured
`model`, `max_tokens` and `reasoning_effort` — and, as everywhere in this section, no field that
could offer the model a tool. A gateway model **reasons out of the same budget it writes from**,
which is why this backend's `max_tokens` default is larger and the effort is a setting of its
own: an answer that stops at the budget with no text (all of it spent reasoning) fails by name
rather than summarising to nothing, and the failure says which of the two settings to move. The
identity file is re-read on rotation exactly as above. Settings that belong to the Messages
backend (`dialect`, `project`, `region`, `api_key_file`, the bearer settings) are refused by
name here, and `reasoning_effort` is refused there: a section copied from one backend to the
other fails loudly instead of half-applying. A section with no `backend` at all keeps meaning
the Messages API summariser, byte for byte — including its cache keys.

### Switching models is configuration only

The backend and the model are switches in this section, never code paths: the gateway client
sends `model` exactly as written to `{base_url}/chat/completions`, and the three configurations
below are complete sections (an overlay naming `[summaries.llm]` replaces the section whole, so
write all of it). Switching re-derives summaries under the new cache key as rows are viewed;
thread names are kept.

A Spark-class reasoning model on a chat-completions gateway, at the default effort:

```toml
[summaries.llm]
backend = "meta_gateway"
base_url = "https://models.gateway.example/v1"
model = "muse-spark-1.4-internal"               # the recommended Spark; "muse-spark-1.3-internal" rolls back (#1275)
client_identity_file = "/path/to/identity.pem"
ca_bundle_file = "/path/to/private-root.pem"
reasoning_effort = "low"                         # the default; "minimal" is faster, "off" omits the field
max_tokens = 2048                                # this backend's default; reasoning spends it too
```

Back to a small Messages model — the pre-existing path, unchanged (the Vertex spelling of the
same switch is the gateway section above):

```toml
[summaries.llm]
dialect = "anthropic"
api_key_file = "/run/secrets/anthropic-api-key"
model = "claude-haiku-4-5"                       # the default
```

Another vendor's reasoning model on its own chat-completions gateway is the same backend with
two lines changed — measured working this way against a `gpt-6-luna` deployment, whose gateway
requires the `max_completion_tokens` spelling this client already sends:

```toml
[summaries.llm]
backend = "meta_gateway"
base_url = "https://other.gateway.example/openai/v1"
model = "gpt-6-luna"
client_identity_file = "/path/to/identity.pem"
ca_bundle_file = "/path/to/private-root.pem"
reasoning_effort = "low"                         # or "off" for a model that refuses the field
```

### A Muse harness process (`muse_exec`)

Where an AI gateway refuses inference from an identity with no agent attribute — whatever model
is asked for — a service running as its operator cannot call it in process, and must not borrow an
agent's certificate to try (`#2964 vibe-talk-summariser-gateway-403`). The public `muse` launcher
is the sanctioned way in: it jails the harness and provisions its agent identity itself. This
backend starts that launcher as a child of this service, once per call:

```toml
[summaries.llm]
backend = "muse_exec"
model = "my-small-muse-model"          # required: no model name is built in
reasoning_effort = "low"               # the default; "minimal" is faster
pool_size = 2                          # harness processes at once, 1-4
timeout_secs = 60                      # one call, harness start included
# muse_program = "muse"                # the public launcher, never a binary it starts

[summaries.llm.models]                 # per-kind chains, as on the HTTP backends
message = ["my-small-muse-model", "my-stable-muse-model"]
thread_name = ["my-small-muse-model", "my-stable-muse-model"]
side_agent = ["my-small-muse-model", "my-stable-muse-model"]
```

Each call is a fresh `muse exec` with the empty preset and every tool surface off — no shell, no
writes, no web, no reminders, no questions back, no session log, and none of the operator's
personal rules or skills — so one channel's fenced text can leak into no other summary, and a
model offered no tool cannot call one. The prompt travels in a private file in an empty directory
of its own, never in an argument a process listing would show. Fresh rather than warm on
measurement: a warm host answered no faster than an isolated call and took fewer isolation
settings. Expect seconds per summary, harness start included, where a direct gateway call takes
about one; that is the compromise this backend is. A semaphore bounds the processes in flight, a
call that outlives `timeout_secs` is ended with everything it started, and the fallback chain,
cool-down and loud health are the shared ones, so a withdrawn preview model gives way to the next
configured model instead of failing every row. Each answered call logs its kind, model, time and
token counts, and no text. Discuss answers through the same tool-free call at medium effort, so
the gateway backend's read-only Discuss tools are not available here. This server holds no gateway
credential for this backend and refuses the HTTP backends' keys by name. One real call against
synthetic text, only when asked: `VIBE_TALK_MUSE_SMOKE_MODEL=<model> cargo test --lib muse_exec --
--ignored` from `vibe-talk/`.

Under systemd, the unit needs two allowances for the launcher, learned the hard way on a live
deployment. The launcher's sandbox bind-mount helper is setuid, so `NoNewPrivileges=true` stops
it; and `PrivateTmp=true` in an unprivileged user manager puts the service in a user namespace,
where the same helper fails with `Error setting effective UID to root: EINVAL` even with privileges
allowed. A drop-in beside the unit therefore says:

```ini
# ~/.config/systemd/user/vibe-talk-slack.service.d/70-muse-harness.conf
[Service]
NoNewPrivileges=false
PrivateTmp=false
Environment=TMPDIR=%h/.local/state/vibe-talk-slack/tmp
MemoryHigh=1536M
MemoryMax=2G
```

The `TMPDIR` is a 0700 directory of the service's own, created before the first start; each call
makes a 0700 directory under it, points the harness's own `TMPDIR` there, and removes the lot when
the call ends, launcher session files included. Memory is sized for the service plus the pool: a
service peaking near 360 MB and two harness processes at roughly 400 MB each, with headroom, is
the 2G above; a larger `pool_size` wants proportionally more. Everything else about the unit's
hardening — umask, core limit, CPU and task quotas — stays as it was. After writing the drop-in,
reload the user manager and restart the service; the first thread name or summary in the log
(`the muse harness answered one summariser call`) is the proof, and a harness that cannot start
shows up there by name and in the summariser health banner rather than failing silently.

### Every setting

| Setting | Default | Notes |
|---|---|---|
| `backend` | `messages_api` | `messages_api`, `meta_gateway`, `claude_session` or `muse_exec`; absent means `messages_api`, as before |
| `dialect` | `anthropic` | `messages_api` only: `anthropic` or `vertex` |
| `base_url` | per dialect | `https://` only; plain `http://` is accepted for a loopback address (a local mock or sidecar). No credentials, query or fragment. **Required for `meta_gateway`** |
| `model` | `claude-haiku-4-5` | letters, digits, `-`, `.`, `_`, `@`. Never taken from `summaries.model`. **Required for `meta_gateway` and `muse_exec`** (no default) |
| `models` | none | optional per-kind models (`#1324 per-kind-summarizer-model`): a `[summaries.llm.models]` table with any of `message`, `thread_name`, `digest`, `side_agent`; an absent kind uses `model`. Cache keys use the effective model per kind. On the ElevenLabs agent backend (maintained, first-class) there is no `[summaries.llm]` section: every kind is served by the one configured agent and thread naming is not offered |
| `reasoning_effort` | `low` | `meta_gateway` and `muse_exec`: `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, or `off` (send no effort field, for a model that refuses one) |
| `project`, `region` | — | Vertex only, and required there |
| `api_key_file` | — | **required for `anthropic`**; on `vertex`, sent only when set; refused on `meta_gateway` |
| `bearer_token_file` | — | Vertex only; re-read on every call |
| `bearer_token_command` | — | Vertex only; an argument list, run without a shell, 20-second limit; not with `bearer_token_file` |
| `client_identity_file` | — | PEM certificate chain and private key; re-read when it changes. **Required for `meta_gateway`** |
| `ca_bundle_file` | — | PEM roots to trust in addition to the public ones |
| `extra_headers` | none | a table of headers sent on every call; **not for secrets**: the headers this server sets itself (`x-api-key`, `authorization`, `anthropic-version`, `content-type`, …) are refused, and so is any name containing `auth`, `cookie`, `credential`, `key`, `passwd`, `password`, `secret`, `session`, `signature` or `token` |
| `max_tokens` | `120` (`2048` for `meta_gateway`) | output budget per call, `1`–`4096`; on the gateway it also pays for reasoning |
| `timeout_secs` | `30` | per HTTP request, `1`–`600`; also how long, in all, a summary may wait for rate-limit slots |
| `requests_per_minute` | `15` | client-side ceiling across summaries and thread names; at least `1` |
| `burst` | `3` | calls that may go out back to back before the pace applies; at least `1` |
| `muse_program` | `muse` | `muse_exec` only: the public launcher to start, never a binary it starts |
| `pool_size` | `1` (`2` for `muse_exec`) | harness processes at once: `claude_session` 1–2 warm sessions, `muse_exec` 1–4 calls in flight |

Every path must be absolute. **Secrets are only ever read from files or a command, at call time,
and never logged**; writing `api_key` or `bearer_token` inline is refused at startup by name. Of
this section, only the settings that change the wording are part of the summary cache key —
`dialect`, `model` and `max_tokens` for `messages_api`; `model`, `max_tokens` and
`reasoning_effort` for `meta_gateway` (whose backend slug is in the key besides): changing
one re-derives every summary and thread sentence (thread names are kept; see below), while
rotating a credential or moving an endpoint does not. Of the other `[summaries]` settings, every
one that changes what a summary says is part of the key too; `threshold_chars`,
`reply_timeout_seconds` and `thread_naming_interval_seconds` are not (see
[Summaries are kept](#summaries-are-kept)).

### No tools, by construction

Summarising is "here is some text, say what it is", so the request is one system instruction and
one user turn — and the request types in `src/summarize/messages_api.rs` and
`src/summarize/meta_gateway.rs` **have no `tools` or `tool_choice` field at all**, so nothing can
attach one, and tests assert the serialized bodies carry neither. Everything another person
wrote travels inside the untrusted-content fence, never in the instruction. A model offered no
tool cannot call one, whatever the channel text asks of it.

### The rate limit

Every call — summaries and thread names alike — goes through one client-side token bucket:
`burst` at once, then `requests_per_minute`. Calls over the limit **queue, first come first
served**. A summary someone is waiting for has `timeout_secs` in all to get a slot, retries
included; when its place in the queue is further away than that, it is turned away at once and
says it was rate-limited. Background thread naming queues separately, behind every waiting summary,
and leaves one token spare for the next one.

A `429` from the provider pauses **every** caller for its `Retry-After` (at most fifteen minutes)
and then resumes at the steady pace. A pause only ever takes allowance away — nothing accrues
while the provider is refusing — so even a provider that answers everything with `429` and
`Retry-After: 0` is called no faster than the configured limit. A `429`, `503` or `529` is tried at
most three times in all.

### Thread names

Names are produced **in the background, never on the read path**: a thread-list read by a
write-scope token queues the threads that are due, and they are named one at a time — read the
thread's root and newest messages, one call, file the result. A read token is shown names that
exist but never causes a call. A name produced after a page was read reaches it on its next
refresh, a forward delta included. A thread whose naming failed is left alone for ten minutes. The
model must answer a name of two to four lowercase hyphenated words (`[a-z0-9-]`, at most 40
characters); any other answer fails that naming by name rather than being cut into shape.

**How often a channel is read for names.** Each naming reads its thread from the chat provider,
and through a bridge one read can cost many upstream calls, so those reads are budgeted per
channel:

* **At most one naming read per channel every `summaries.thread_naming_interval_seconds`**
  (seconds; default `30`; `0` to `3600`, where `0` spaces them not at all and they are still made
  one at a time). Twenty threads falling due in a minute cost two reads, not twenty.
* Due threads wait in their channel's queue: at most 32 per channel (when it is full, a thread
  that would be read before the one that would be read last takes its place) and 256 in all.
* They are read **a thread with no name yet before one due only a fresh sentence, then newest
  activity first** — the newest a write-token read has shown, so a waiting thread that gets a new
  reply moves up. **A thread that has waited four intervals (two minutes by default) goes ahead
  of every thread that has not, the earliest queued first**: however fast threads fall due, once a
  thread has waited that long no thread queued after it is read first, so busier threads cannot
  keep an older or quieter one waiting for ever. It is read within 36 intervals of being queued
  (18 minutes by default, and usually at the turn after it is overdue), whatever the interval —
  unless more than 32 threads wait at once, and a full queue gives its place to one that would
  be read before it while it is not yet overdue. With an interval of `0` every waiting thread is
  overdue at once, and the queue is first come first served.
* That bound holds while the channel is read at its budget. A channel read more slowly — paused
  after a provider failure (below), or waiting while threads in other channels are named, one at
  a time — drops a thread that has waited 30 minutes or 37 intervals, whichever is longer, without
  reading it; the next write-token read that finds it still due queues it again.
* **A thread is named only from the read made at its turn.** A thread already waiting keeps its
  time in the queue when a later page shows it changed — a reply edited, a reply added — and its
  name is made from what the provider says then, never from a copy the page held. The copy a
  forward delta carries with the new name is that read's too, not the one the thread was queued
  with, so a page that saw the thread change while it waited is not given back an older reply
  count or last activity. When that read says it is behind, with a bridge's `as_of`, the copy is
  the one the latest page to show the thread showed, as for a thread already named, so a reply
  deleted while the thread waited is not brought back either. A thread deleted while it waited is
  not named, and is not carried on a delta.
* **A read that is behind is not made again at every turn.** The sentence is filed at no fewer
  messages than the most replies any page showed for the thread while it waited, before the read
  began, so no page showing that count finds the thread due again — not even one a bridge answers
  from its cache now and then, with more replies and older activity than the rest. A read that is
  behind — a bridge's `as_of`, or, should a provider's thread view count fewer replies than its
  list, that view — answers the same at every turn, and would otherwise cost a read and a model
  call at every interval for as long as it stayed behind. When the read says it is behind with
  `as_of`, the sentence is filed at exactly what those pages counted, never at what the read
  counted: a copy from before a reply was deleted still counts it, and filed at its count the
  sentence would keep the deleted reply's text past the next reply, which would not make the
  thread due.
* **After a provider failure on a naming read — an HTTP 5xx, a read that never completed or took
  longer than five minutes, or a rate limit the client could not wait out — no thread in that
  channel is read for names for ten minutes.** Other channels go on at their own pace.
* Taking a channel off the list drops its queue; a naming already under way there files nothing.

**A name is chosen once and kept.** Both halves live in the summary cache, by different rules:

* The **name** is filed outside every summary policy. Changing the model, a prompt, `max_tokens` or
  any other summary setting keeps it, and ordinary summary traffic cannot evict it — names are
  counted separately against `storage.max_summaries`. A store that cannot be read is never taken
  to mean "no name": nothing is queued for that thread, and a naming re-reads the filed name before
  writing, so a hiccup cannot give a thread a second name.
* The **sentence** is filed under the summary policy like any summary, so a policy change asks for
  a fresh sentence — and keeps the name.

Names are still subject to `storage.summary_retain_days`, counted from the last time the name was
written: on every naming and sentence refresh, and at most daily when a thread list read with the
write token shows the thread active since (the sentence's row is kept alive at the same time). A
thread that stays quiet, or unread, for longer than that gets a new name when it is next listed.
Taking a channel off the list deletes its sentences and keeps its names, so it comes back under
the names you knew. The purge removes names with everything else. With no `storage.path`, names
last for the life of the process.

### What leaves this server

**The text of every message being summarised, and of every thread being named, is sent to the
model provider you configured**, together with its authors' display names. Nothing else is: no
read state, no tokens, no other channel. Choose the provider accordingly, and leave
`[summaries.llm]` out where that is not acceptable.

### Summaries are kept

**The problem.** A summary costs a model call, and the reader sees one row per long message on
every page load. A summary the store already holds should never be asked for again because the page
was reloaded, the server restarted, or a setting changed that changes no word of it.

**What you get.** `#208 persistent-cache`, milestone `summary-keep`:

* **A hit costs no chat call.** The page asks for a summary of a row it has just drawn, so the text
  is still in the server's thirty-second read-ahead memory (the one read-aloud uses); a stored
  summary of exactly that text is answered from there, without reading the channel again. A page
  reload in summary mode with twenty long rows therefore costs no chat calls when the summaries are
  asked for within thirty seconds of the page's own read, and one shared window read otherwise:
  rows that miss together share one fetch rather than one each. That memory is cleared by an
  adapter's pushed edit or delete, by a delta that reports a deletion, and by the purge, so a
  summary is never made from text older than the page was shown and a pushed delete is honoured at
  once. On a provider whose feed carries no deletes, a message deleted upstream in those thirty
  seconds can still have its stored summary shown — the same window read-aloud accepts.
* **Only a change of wording makes a summary unreachable.** The cache key's policy version hashes
  the prompt and whatever the summariser adds to it, the backend, `model`, `target_chars`,
  `context_messages`, `max_per_socket`, `socket_idle_seconds`, and `[summaries.llm]`'s wording
  settings (`dialect`, `model` and `max_tokens`; for `meta_gateway`, `model`, `max_tokens` and
  `reasoning_effort`). `threshold_chars` (which messages are summarised),
  `reply_timeout_seconds` (how long one is waited for) and `thread_naming_interval_seconds` (when a
  thread is named) are not in it, and neither is the length an answer is cut at. The version is
  `v2-…`; the first start after this change re-keys every summary filed under the previous `v1-…`
  version of the same configuration instead of deleting it, and logs `re-keyed=N swept=M` at INFO
  on every start — `re-keyed=0 swept=0` once there is nothing left to move.
* **An answer is stored whole and cut when it is shown.** A summary is filed as the model wrote it
  (flattened, up to four times the cut length, as a backstop against a model that ignored the
  instruction) together with the length it was cut at, if it was. It is cut to the length in force
  when it is served: 640 characters for the default `target_chars` of 160. So a change of that
  length needs no new answer — unless a stored one was cut shorter than the new length: then a
  write-token request asks for it again and files the whole answer, and a read-token request is
  shown the shorter text it has, with no model call. Thread sentences are kept the same way.
* **What is spent is counted.** `GET /api/v1/diagnostics` has a `summaries` section of counts since
  the server started: `requests`, `hits`, `hits_without_upstream`, `shared_fetch_joins`,
  `upstream_window_fetches`, `misses`, `generated`, `regenerated_below_cap` and
  `served_below_cap_read_scope`. Numbers only; no key, id or text is logged for any of it.

**What it depends on.** A store (`storage.path`); without one every summary is generated afresh,
as before. Nothing else.

### One config file, two hosts

A configuration file shared between hosts cannot carry one host's credential paths or gateway. Give
that host an **overlay** instead:

```sh
vibe-talk --config /etc/vibe-talk/shared.toml --config-overlay /etc/vibe-talk/this-host.toml
# or
VIBE_TALK_CONFIG_OVERLAY=/etc/vibe-talk/this-host.toml vibe-talk --config /etc/vibe-talk/shared.toml
```

where `this-host.toml` holds just the `[summaries.llm]` section. An overlay's tables **merge** into
the configuration key by key; a key it sets replaces the shared file's, and everything it does not
mention is left alone. An array is replaced whole, so an overlay that writes `[[channels]]`
replaces the channel list.

**`[summaries.llm]` is replaced whole, not merged.** An overlay that names it carries the complete
section and inherits nothing from the shared file's. That is deliberate: a host moving from the
shared file's `dialect = "anthropic"` to its own Vertex gateway must not inherit the shared
`api_key_file`, or the Anthropic key would be sent as `x-api-key` to the gateway. A partial section
in an overlay is checked on its own and refused by name if it cannot stand alone.

`--config-overlay` repeats and applies in order; `VIBE_TALK_CONFIG_OVERLAY` takes `:`-separated
paths applied after the flags. Every file is checked on its own before anything is merged, so a
mistake is reported against the file that has it, at its own line. A named overlay that does not
exist stops the server; each one in use is named in the startup log.

**Honesty note.** All of this is tested against a local mock Messages API that records what it is
sent — the URL, every header, and the body — and answers text, plain-text gateway errors, `429`s
and overloads. The client certificate is tested in a real TLS handshake against a loopback server
that requires one: the configured identity is the one presented, a rotated one is presented after
it changes on disk, and a client without one is refused. It has not yet been run against a live
model provider or a real gateway.

## Configuration

| Setting | File | Environment | Notes |
|---|---|---|---|
| Bind address | `server.bind` | `VIBE_TALK_BIND` | `0.0.0.0:8080` in a container |
| Public URL | `server.public_url` (or `server.public_base_url`) | `VIBE_TALK_PUBLIC_BASE_URL` | the address a phone opens the app at; `vibe-talk pair-link` builds its link on it. See [Pairing a phone](#pairing-a-phone) |
| Time zone | `server.timezone` | `VIBE_TALK_TIMEZONE` | IANA name, default `UTC`; an unknown one refuses to start |
| Startup probe wait | — (flag `--startup-probe-wait SECONDS`) | `VIBE_TALK_STARTUP_PROBE_WAIT_SECONDS` | how long, in all, the startup channel probe waits out the chat provider's rate limits before the server gives up and exits; default `300`, `0` gives up at the first rate limit, anything but a whole number of seconds refuses to start. See [The startup channel probe](#the-startup-channel-probe) |
| App name | `server.app_name` / `server.short_name` | `VIBE_TALK_APP_NAME` / `VIBE_TALK_APP_SHORT_NAME` | what the installed app is called, default `vibe-talk`: the manifest's `name`, the page's title and sign-in heading. `short_name`, the label under the icon, defaults to `app_name`. At most 64 characters, not blank, no whitespace at either end and no control characters, or the server refuses to start. Give each deployment its own, so two installed on one phone are told apart; see [Installing the reader](#installing-the-reader) |
| Fetch size | `chat.default_fetch_limit` / `chat.max_fetch_limit` | — | messages a read returns by default and at most, default `50` / `100`; older files set them under `[discord]`, and setting one in both places is refused |
| Count ceiling | `chat.max_count_scan` | — | how many messages a count may walk, default `500`; also accepted as `discord.max_count_scan` |
| Provider request timeout | `discord.request_timeout_seconds` | — | seconds for one ordinary provider HTTP request, default `20`, range `1`–`120`; compatible bridges may need longer |
| Live poll interval | `discord.live_poll_seconds` | `VIBE_TALK_LIVE_POLL_SECONDS` | seconds between inbound reads per channel; **`0` (default) is OFF**, and under `5` is refused |
| Live adapter token | `ingest.token` | `VIBE_TALK_INGEST_TOKEN` | **secret**, optional, ≥ 24 chars and distinct from both API tokens; authenticates normalized event push, content-free change hints, and a provider's own stream records at `/api/v1/live/tail` ([Stream records](#stream-records)). Full events for a polled provider are refused with `409 channel_is_polled`; hints and stream records may safely coexist with polling, because a hint wakes the poller's own cursor and a record's message is published once between the record and the poller |
| Relist interval | `ingest.relist_seconds` | — | optional; `0` (the default) or 30 to 86400 seconds. Each channel of a provider that takes stream records has its newest page and its recently active threads read again on this interval, and the edits and deletions found go out as live updates ([Stream records](#stream-records)) |
| Relist threads | `ingest.relist_threads` | — | optional; default `4`, 0 to 16: the recently active threads of one channel each relist reads |
| Channel registration | `discord.channel_registration` | — | **off by default**; enable only when `discord.api_base` is a compatible bridge implementing `POST /channels` and `DELETE /channels/{id}` |
| Upstream read marks | `discord.upstream_read_marks` | — | **off by default**; enable only when `discord.api_base` is a compatible bridge implementing `POST /channels/{id}/read` |
| Chat service name | `discord.provider_name` | — | `Discord`; set to the source service's name (for example, `Google Chat`) when using a compatible HTTP bridge |
| Post size | `discord.max_post_chars` / `discord.max_post_bytes` | — | the most one message may hold, in characters and in UTF-8 bytes; a longer one is cut into parts. Discord itself: 2,000 characters, never more. A bridge: what you set, and 2,000 characters when you set neither, so an upgrade never sends a bridge a longer message than it has accepted before. A bridge with `markup = "google-chat"` is also held to Google Chat's 32,000 bytes and refuses a larger setting; set `max_post_bytes` to what the bridge itself accepts, up to that. Under `500` is refused. Also accepted on every `[[providers]]` entry; see "A long message stays one message where it can" under [What it does in v0](#what-it-does-in-v0) |
| Message markup | `discord.markup` | — | how the service writes message text, for the page's renderer: `discord` (default), `google-chat` for a bridge serving Google Chat, where `*a*` is bold and a link may arrive as `<https://…\|label>`, and whose posts go with their mention syntax made inert (see "Names written with @ never notify anyone in Google Chat"), or `slack` for a bridge passing Slack's text through. A Slack provider is always `slack` and refuses the key. See [How message text is drawn](#how-message-text-is-drawn) |
| Thread protocol | `discord.thread_api` | — | `native` (default) for Discord, `bridge` for the normalized endpoints below, or `off` to disable child-thread timelines; an added source that identifies one upstream conversation remains an ordinary channel-picker entry in every mode |
| Bridge recent read | `discord.recent_view` / `discord.recent_view_shadow` | — | `thread_api = "bridge"` only, refused otherwise: which endpoint answers a read of a channel's most recent messages, `messages` (default) or `flat`, and whether `messages` reads are checked against Flat for diagnostics, one at a time once recent reads stop (default `false`; refused with `flat`) — see [A bridge's recent read through Flat](#a-bridges-recent-read-through-flat) |
| Bridge range reads | `discord.range_reads` | — | `thread_api = "bridge"` only, refused otherwise; default `false`. On, `/page` through a span and `/count` since an instant ask the bridge for the window itself — see [A bridge's range reads](#a-bridges-range-reads) |
| Bridge lookups by id | `discord.id_reads` | — | `thread_api = "bridge"` only, refused otherwise; default `false`. On, speech preparation of a thread, a thread summary's parts and a message by id ask the bridge for every message at once — see [A bridge's lookups by id](#a-bridges-lookups-by-id) |
| Bridge channel heads | `discord.head_reads` | — | `thread_api = "bridge"` only, refused otherwise; default `false`. On, the newest message of several channels is one request to the bridge — see [A bridge's channel heads](#a-bridges-channel-heads) |
| Bridge recent reads of several channels | `discord.recent_many_reads` | — | `thread_api = "bridge"` only, refused otherwise; default `false`. On, the newest messages of several channels are one request to the bridge — see [A bridge's recent reads of several channels](#a-bridges-recent-reads-of-several-channels) |
| Bridge reads of several threads | `discord.thread_reads` | — | `thread_api = "bridge"` only, refused otherwise; default `false`. On, the newest messages of several threads of a channel are one request to the bridge — see [A bridge's reads of several threads](#a-bridges-reads-of-several-threads) |
| Discord bot token | `discord.bot_token` | `VIBE_TALK_DISCORD_BOT_TOKEN` | **secret** |
| Read token | `auth.read_token` | `VIBE_TALK_READ_TOKEN` | **secret**, ≥ 24 chars |
| Write token | `auth.write_token` | `VIBE_TALK_WRITE_TOKEN` | **secret**, ≥ 24 chars, must differ |
| Voice-only token | `auth.voice_token` | `VIBE_TALK_VOICE_TOKEN` | **secret**, optional, ≥ 24 chars and distinct from both API tokens; opens `GET /api/v1/voice-socket` and no other route — see "Relaying the voice socket" |
| Channels | `[[channels]]` | `VIBE_TALK_CHANNELS` | `id:label:rw` / `id:label:ro`, comma separated; a fourth field, or `provider` in the file, names the channel's provider |
| More providers | `[[providers]]` | — | see [Several chat providers in one server](#several-chat-providers-in-one-server) |
| Backfill pace | `[[providers]] backfill_requests_per_minute` | — | the most requests the message cache's backfill sends this provider in any minute, all its walks together (one read may send several: a page of system events, a long thread): default `20` for `kind = "slack"`, `30` for `kind = "discord"` (and the `[discord]` section), 1 to 50. A ceiling of our own under the provider's published limits; the provider's rate limits slow the backfill further. See "Rate limits" under [The backfill](#the-backfill). `#602 history-settings-and-limits` |
| A provider's token | `providers.<key>.token` | `VIBE_TALK_PROVIDER_<KEY>_TOKEN` | **secret**; the key upper-cased with `-` as `_`, so `google-chat` reads `VIBE_TALK_PROVIDER_GOOGLE_CHAT_TOKEN` |
| ElevenLabs agent id | `elevenlabs.agent_id` | `VIBE_TALK_ELEVENLABS_AGENT_ID` | public |
| Read-aloud backend | `read_aloud.backend` | `VIBE_TALK_READ_ALOUD_BACKEND` | `elevenlabs` (default), `browser` for the device speech engine, or `conversation` to use the configured `vibe-talk-v1` agent |
| Conversation backend | `conversation.backend` | — | `elevenlabs` (default), `websocket` for a deployment-managed `vibe-talk-v1` endpoint, or `s2s` for the same wire with a native speech-to-speech deployment (Allentown S2S behind the Cosmos shim) behind the socket; `s2s` also carries `conversation.s2s_client_id` (the deployment's own Cosmos client_id) and `conversation.s2s_tier` (the S2S checkpoint's ServiceRouter tier) |
| Conversation WebSocket | `conversation.websocket_url` | — | required for the `websocket` backend; keep private endpoints in deployment configuration. A path such as `/ws?mode=…` means the page's own host, so one configuration serves every host that puts a bridge behind its front door at that path. A bridge authenticates nobody, so do not route a front door to it directly: set `conversation.relay_upstream`, and the page's socket goes through this server (see "Relaying the voice socket") |
| Conversation label | `conversation.label` | — | provider name shown in the UI and its connection errors |
| Voice relay upstream | `conversation.relay_upstream` | — | optional absolute `ws://` or `wss://` URL of the bridge this server relays the page's socket to (`/api/v1/voice-socket`); keep that bridge on loopback — see "Relaying the voice socket" |
| Read-aloud relay token | `read_aloud.websocket_token_file` | — | optional file holding another server's voice-only token, sent as `Authorization: Bearer` when dialing `read_aloud.websocket_url`; read at each connection |
| Read-aloud relay roots | `read_aloud.websocket_ca_file` | — | optional PEM file of certificates trusted, beside the bundled public roots, when dialing a `wss://` `read_aloud.websocket_url` |
| Prepare bodies for speech | `speakable.enabled` | `VIBE_TALK_SPEAKABLE` | **on by default**; off relays exactly what was typed. Does not affect the time-zone conversion. A value that is neither `true` nor `false` refuses to start |
| Single newlines in a message | `render.single_newline` | — | `"soft"` (default): a single newline inside a paragraph is a space and the screen wraps the lines; `"hard"`: every newline is a line break, chat's old rule. See "How message text is drawn" |
| Reference ids as links | `render.reference_links` | — | none by default; a list of `{ pattern, url }`, a regular expression and the address an id it matches links to (`$1`, `${name}` name its groups, percent-encoded; the host is the template's). A rule that cannot be used refuses to start. See "How message text is drawn" |
| ElevenLabs API key | `elevenlabs.api_key` | `VIBE_TALK_ELEVENLABS_API_KEY` | **secret**, needed to mint signed URLs and for the ElevenLabs read-aloud backend |
| Your own Discord user id | `discord.owner_user_id` | `VIBE_TALK_DISCORD_OWNER_USER_ID` | public; **cannot be derived** — see below. Without it, messages you type into Discord yourself are drawn as a third party |
| Your coding agents' accounts | `discord.coding_agent_user_ids` | — | public; a list of account ids, at most 32. The channel view draws each as the coding agent and no other bot; unset, the one bot in a channel besides this server is guessed to be it. See [Who the coding agent is](#who-the-coding-agent-is) |
| ElevenLabs voice id | `elevenlabs.voice_id` | `VIBE_TALK_ELEVENLABS_VOICE_ID` | public; **optional** — read-aloud borrows the configured agent's own voice when this is unset |
| ElevenLabs API base | `elevenlabs.api_base` | `VIBE_TALK_ELEVENLABS_API_BASE` | `https://api.elevenlabs.io/v1` |
| Storage path | `storage.path` | `VIBE_TALK_STORAGE_PATH` | absolute; unset means **no durable state** |
| Conversations kept | `storage.max_conversations` | — | default `50`, oldest dropped first |
| Turns per conversation | `storage.max_turns_per_conversation` | — | default `1000`, then `413` |
| Cached summaries kept | `storage.max_summaries` | — | default `2000`, least recently written dropped first |
| "Dealt with" marks kept | `storage.max_dismissals` | — | default `10000`, oldest dropped first; **not** bounded by age, see below |
| Retention age | `storage.retain_days` | — | default `30`; `0` means no age limit; conversations, since their last turn |
| Summary retention age | `storage.summary_retain_days` | — | default: `retain_days`; `0` means no age limit; cached summaries, thread sentences and thread names, since their last write-token use. Keep it within how long the chat provider keeps messages |
| Summary threshold | `summaries.threshold_chars` | — | below this nothing is summarised, default `400` |
| Summary width | `summaries.target_chars` | — | default `160` |
| Summary context | `summaries.context_messages` | — | preceding messages shown as context, default `3` |
| Summary model | `summaries.model` | `VIBE_TALK_SUMMARY_MODEL` | nothing reads it (`[summaries.llm]` names its own `model`); it only moves the cache key |
| Summariser | `[summaries.llm]` | — | present: one direct HTTP call per summary and thread name (`backend` selects Messages API or AI gateway), see [Summaries](#summaries); absent: the ElevenLabs agent in `[elevenlabs]`. `summaries.backend` / `VIBE_TALK_SUMMARY_BACKEND` were removed with the extractive summariser: `extractive` is now refused at startup by name, `elevenlabs_agent` starts with a loud warning that it selects nothing, and anything else is refused as unknown. Delete the line |
| Direct HTTP summarisers | `summaries.llm.*` | — | backend, dialect, endpoint, model, reasoning effort (gateway), credentials **from files only**, timeout and rate limit; every key is in [Summaries](#summaries) |
| Agent conversation budget | `summaries.max_per_socket` | — | summaries one conversation serves before it is recycled, default `8`, minimum 1 |
| Agent conversation idle close | `summaries.socket_idle_seconds` | — | default `30` |
| Agent turn deadline | `summaries.reply_timeout_seconds` | — | one turn, and one opening handshake, default `30`, minimum 1 |
| Thread-naming read budget | `summaries.thread_naming_interval_seconds` | — | seconds between two reads of a channel's threads to name them, default `30`, `0` to `3600` (`0`: not spaced, still one at a time); not part of the summary cache key — see [Thread names](#thread-names) |
| Resuming | `replay.enabled` | `VIBE_TALK_REPLAY_ENABLED` | **off by default**; on, every new call re-sends earlier conversation content to the vendor. The ElevenLabs backend always carries it; with `conversation.backend = "websocket"` it is offered only once the bridge lists `replay` in its `session_started`, which this server asks it at startup — until then the page is told replay is off and Settings disables the switch, saying why. See [Resuming on the websocket backend](#resuming-on-the-websocket-backend) |
| Replay budget | `replay.max_chars` / `replay.max_turns` | `VIBE_TALK_REPLAY_MAX_CHARS` / `_TURNS` | default `6000` / `40`; oldest dropped first; `0` is refused, not "unlimited" |
| Replay transport | `replay.transport` | `VIBE_TALK_REPLAY_TRANSPORT` | `contextual_update` (default) or `client_data` |
| Recap in the profile | `replay.bridge_fetches_profile` | — (file only) | **off by default**; on says the `vibe-talk-v1` bridge fetches `GET /api/v1/voice-agent` with the write token as each session opens and uses `prompt.text` verbatim, so a bridge that lists no `replay` is handed its recap there. See [A recap in the profile the bridge fetches](#a-recap-in-the-profile-the-bridge-fetches) |
| Speech hold level | `conversation.speech_hold_dbfs` | — (file only) | default `-42`, from `-90` to `-10`: the microphone level (one capture buffer's RMS, in dBFS) at or above which the page takes you to be speaking and holds its own messages. See [The page waits for you to stop speaking](#the-page-waits-for-you-to-stop-speaking) |
| Speech hold cap | `conversation.speech_hold_cap_seconds` | — (file only) | default `20`, at most `60`; the longest one page message waits for your speech; `0` turns the hold off |
| Config file path | — | `VIBE_TALK_CONFIG` | or `--config` |
| Config overlays | — | `VIBE_TALK_CONFIG_OVERLAY` | or `--config-overlay`, repeatable; TOML laid over the config file table by table, see [One config file, two hosts](#one-config-file-two-hosts) |
| Message cache | `[message_cache]` | — | **filled from what write-scope and server-owned reads see; reads are answered from it only with `serve = true`** (`#208 persistent-cache`, `#384 cache-serve`). At startup, `enabled = true` registers the file in the sidecar `<storage path>.message-cache.json` and then opens it; `enabled = false`, or the owner's off recorded in that sidecar, erases every cache file this server made; an absent table opens nothing, warns at every start while a file from an earlier configuration is present, and erases it once the table has been absent for seven days. Keys: `enabled` (default `false`), `serve` (default `false`: answer a newest timeline page and a fresh newest window from the cache at once, refreshing from the provider in the background; needs `enabled = true`), `path` (absolute; default beside `[storage] path`, never equal to it), `max_days` (default `90`, 1 to 365), `max_megabytes` (default `256`, 16 to 4096, counting the `-wal` and `-shm` files), `backfill` (chosen at setup, see [The backfill](#the-backfill): `recent`, the default, `adaptive` being its earlier name, keeps each cached channel's last `recent_days` read and re-read while its provider is otherwise idle; `full` does that and gathers each channel's whole history, walked again every `full_cycle_hours`, with no age limit unless `max_days` is given, then 1 to 36500, and `max_megabytes` up to 16384; or `off`), `recent_days` (default `14`, 1 to 365), `rewalk_hot_hours` (default `24`, 1 to 168) and `rewalk_hot_minutes` (default `60`, 5 to 1440): the hot walk's stretch and interval, `rewalk_recent_hours` (default `24`, 1 to 168): the recent walk's interval, `full_reads_per_minute` (default `6`, 1 to 50, each provider) and `full_cycle_hours` (default `72`, 24 to 144), `timeline_fallback_ms` (default `10000`, 1000 to 60000: with `serve = true`, how long a page's timeline read waits on the provider before the cache stands in for it, `#611 timeline-read-failures`), and `[[message_cache.channel]]` entries of `id` and `max_days` for a channel kept for a different time. `0` is refused, not read as unlimited; an unknown key is refused; `enabled = true` needs `[storage] path`, where the cache's off switch is kept. An absent table is not the same as `enabled = false`. Turning it on, the preflight, rollback and what erases it: see [The message cache](#the-message-cache) |

Environment wins over file. An empty environment variable is treated as unset, so a runtime that
renders unset variables as `""` cannot blank out a configured value. An unknown key in the file is
an error, not a shrug — a typo'd section name should not silently disable a setting.

## Several chat providers in one server

One running server can read Discord, a compatible bridge for another service such as Google
Chat, and Slack at the same time. You serve one copy of the app, sign in once, and pick any
channel from any of them in the same channel picker.

Each provider is a `[[providers]]` entry with a short `key`. Each channel names the key of the
provider it is read through. The legacy `[discord]` section is still accepted: when present, it
becomes the provider keyed `discord`, and channels that name no provider belong to it.

```toml
[chat]
default_fetch_limit = 50

# A Discord-compatible bridge, for example one that serves Google Chat.
[[providers]]
key = "gchat"
kind = "discord"                         # Discord's HTTP API, or a bridge speaking it
name = "Google Chat"
markup = "google-chat"                   # *a* is bold there; see "How message text is drawn"
api_base = "http://127.0.0.1:18765/api/v10"
token = "REPLACE-ME"                     # or VIBE_TALK_PROVIDER_GCHAT_TOKEN
channel_registration = true
upstream_read_marks = true
thread_api = "off"

[[providers]]
key = "slack"
kind = "slack"
token = "xoxb-REPLACE-ME"                # or VIBE_TALK_PROVIDER_SLACK_TOKEN
owner_user_id = "U0123ABCDEF"
live_poll_seconds = 30

[[channels]]
id = "C0123ABCDEF"
label = "team"
writable = true
provider = "slack"
```

Keys common to both kinds: `key` (1–32 lowercase letters, digits, or hyphens), `kind` (`discord`
or `slack`), `name` (display name; defaults to `Discord` or `Slack`), `api_base`, `token`,
`owner_user_id`, `coding_agent_user_ids` (see [Who the coding agent is](#who-the-coding-agent-is)),
`request_timeout_seconds` (default `20`, range `1`–`120`), `live_poll_seconds`
(default `0`, off; at least `5`), `channel_registration`, and `max_post_chars` / `max_post_bytes`
(the most one message may hold; see the configuration table). Discord-protocol providers also take
`thread_api`, `upstream_read_marks` and `markup`, and with `thread_api = "bridge"` also `recent_view`,
`recent_view_shadow`, `range_reads`, `id_reads`, `head_reads`, `recent_many_reads` and `thread_reads`, with the same meaning as in `[discord]`. Slack providers
also take `registered_channels_writable`, `channel_discovery` and `upstream_clear`; see [Slack](#slack). A key that
does not apply to the provider's kind is refused by name.

Slack providers also take `calls_per_minute` (`#617 cold-load-first-paint`), a table of the most
requests of each Web API method this server sends a minute, all its readers together, 1 to 1000
each; a method with no entry (and every method, unset) has no ceiling of its own. Where another
client shares the token, such as a bridge or a command-line client, set it well under Slack's tier
3 floor of about fifty a minute so that client keeps headroom, for example
`calls_per_minute = { "conversations.history" = 20, "conversations.replies" = 20 }`: one was refused
for a day while this server spent the allowance. Within it a person's request and live work (the live poller,
relist, the probe) may use the whole ceiling and wait for room within their 30 s budget; thread
naming and summaries stop at three quarters and crawl work (backfill, the shadow's check) at half,
refused rather than waiting; and a read the message cache stands in for is refused at once, so the
cache answers it.

A Slack provider measures a message as Slack is sent it, after `&`, `<` and `>` become `&amp;`,
`&lt;` and `&gt;`. Pointed at Slack itself it takes 39,000 characters unless configured, a margin
under the 40,000 past which Slack truncates, and refuses a `max_post_chars` above 40,000. Pointed
at a bridge it takes what `max_post_chars` and `max_post_bytes` say, and 4,000 bytes when neither
is set: what Slack recommends for one message, and what a bridge posting mrkdwn through a
command-line client accepts in one (`#463 slack-text-fidelity`).

How a deployment with several providers behaves:

* **Every channel belongs to exactly one provider.** Reads, posts, threads, read marks, and the
  startup probe for that channel go to that provider and no other. A channel with no provider,
  in a deployment that has several and no `[discord]` section, is refused at startup.
* **The page uses each channel's own provider's capabilities.** `GET /api/v1/client-config`
  lists every provider (`providers`) and each channel's `provider` key. A channel read through a
  provider without threads is shown as a flat history even when another provider has threads.
  The top-level capability flags mean "at least one provider can".
* **The channel picker groups channels by service** (`#355 provider-grouped-channels`) once two or
  more services have channels: one header per service, in the order the `[[providers]]` entries are
  written, and a last "Not connected" group for a channel whose provider is no longer configured.
  The closed picker shows the channel's name; the open list shows the headers. Alt+Up and Alt+Down
  step through the channels in the order shown, across groups. Where two services share a name, the
  header adds the key (`Slack (work)`). With one service the list is flat, as before.
* **Adding a channel from the app** asks each provider whether it recognises the pasted link. A
  provider that is certain wins (Slack recognises its own links and conversation ids). Otherwise,
  the only registration-managing bridge that might accept it is used. Otherwise the app asks you to
  put the provider's key and a colon in front of the link, for example `gchat:https://…`. The
  provider that registered a channel is recorded with it, so it stays with that provider across a
  restart.
* **The add request may name its service** (`#355 provider-grouped-channels`): `provider` in the
  body of `POST /api/v1/channels` is a provider key, and that service's own answer decides between
  registering a link (`source`) and adding a channel id (`id`, with `writable`). A Slack with
  `channel_registration = false` takes its own conversation ids that way, but not its links. With no
  service named, the request is answered as before: a link goes to whichever service registers it,
  and where no service registers channels an id goes to the `[discord]` section's provider, and is
  refused (`provider_required`) when there is none. Showing a hidden channel of the file again needs
  no service. A channel added by id records its provider too, so it keeps it across a restart. An
  unknown key is `unknown_provider`. With one service the field is not read, here or in the channel
  browser.
* **Two accounts of one service** at the same `api_base` (two Slack workspaces, or two Discord
  bots) both work for channels listed in the file. Adding a channel from the app is refused for the
  later one (`provider_namespace_shared`): channels added in the app are recorded by API base, so
  the channel would come back under the first account. The server warns about such a pair at start.
  `#356 provider-namespace-per-key` is the fix.
* **The channel browser** lists each discovery-capable provider in turn, or only one with
  `provider=<key>` (`#355 provider-grouped-channels`), which is what Settings asks for: its entries
  then carry that `provider`, its cursor is refused by any other service's walk, and the walk ends
  with that service's last page. An entry is marked `tracked` when its channel is on the list under
  the service that listed it.
* **The voice agent hears each channel's service** (`#355 provider-grouped-channels`):
  `list_channels`, every channel argument's choices and the unknown-channel answer read
  `team on Slack (id C0123)`, with the key added where two services share a name
  (`Slack (work)`). A model may pass `team on Slack` back as a channel. With one service nothing
  changes.
* **Summaries share one budget.** `[summaries]` and its rate limit serve every service's channels,
  so more services means more channels sharing it; interactive summaries still go before
  background thread names.
* **Live updates are per provider.** Each provider with `live_poll_seconds` set is polled on its
  own interval. An adapter may push events for the others through `ingest.token`, or send a
  content-free hint that wakes a polled provider's existing cursor. Pushed events for a polled
  provider's channels are refused, so no change is delivered twice.
* **Diagnostics check each provider's credential** and name the provider in every channel check.

## Durable state

Almost nothing in this server is remembered. Unless an operator turns on the message cache, a
separate file described in "The message cache" below, nothing about a channel is written to disk.
Either way, the page and the tools read channels from the chat provider. Two short-lived copies
are the exceptions. Both are in MEMORY only, they are kept apart, and both are gone when the process
restarts. Messages fetched for the page in the last 30 seconds are kept so that preparing them
for read-aloud does not fetch them again (`#191 read-aloud-first-lag`, `src/read_ahead.rs`).
Nothing else reads them, a pushed edit or deletion drops the message, two reads that overlap and
disagree about a message keep neither copy, since neither can be shown to be the newer, so the
message is fetched again (`remote-ops-audit`), and the storage purge clears them. Each channel's
newest window is kept so the voice agent's catch-up can answer while the provider is slow
(`#210 voice-catchup-speed`, `src/recent.rs`): the last read of each listed channel plus the changes
pushed to it since. Its last 200 pushed changes are kept beside it, so a read that lands after one of
them does not undo it. The storage purge clears the windows and those
changes too, and a read that was already running when it came keeps nothing when it lands, so the
next catch-up reads every channel afresh. These two are not the only channel text held in memory,
and the purge does not clear the others; "How an operator purges it" lists them. There is exactly
one store, `src/store/`, and it holds these:

* the app's **conversation transcript** — what you said and what the agent said back, and, as
  rows of their own in the same table, a record of each message the voice agent posted, each draft
  that was not sent, and each conversation's start: the recap it was sent and how the call before it
  ended (`#270 voice-transcript-markers`; schema step 17 adds the `turns.detail` column they keep it
  in, see "Migrations" below for taking a file back to step 16);
* **read marks** — how far you have been shown each channel;
* **"dealt with" marks** — which individual messages you have finished with, which is the
  overlay `#50 todo-view` is built on. Two snowflakes and an instant per row, and **no message
  text at all**; and
* **cached summaries** — one short line per long message, filed under the policy that produced
  it. This is the one entry NOT authored by this server: a summary is a model's paraphrase of
  somebody else's message, written from that message and from the messages around it, so it is a
  second at-rest copy of third-party text and is treated as one everywhere below; and
* **channel aliases** — what THIS app calls a channel, one row per configured channel at most.
  Ours and local in the same sense the read marks are: never sent to Discord, renaming nothing
  there. See "What to call a channel". `#39 channel-alias`; and
* **noise rules and "not noise" marks** — which placeholder messages count as read
  automatically, one list for the whole deployment, and the messages you rescued from it. Two ids
  and an instant per mark, bounded by the same count as the "dealt with" marks. See "Messages read
  automatically". `#196 auto-read-noise`; and
* **hidden configured channels** — which channels from the configuration file you took off your
  list. One id and an instant per row, one row per configured channel at most. Like the channels
  added in the app, these are the shape of the list rather than a record of anything read, so the
  purge leaves both alone. See "Taking a channel off the list". `#199 removable-config-channels`;
  and
* **the voice send setting** — whether the voice agent asks before it sends, as the owner last
  chose it: one row, one boolean and an instant. No row means the configured default applies, and
  the purge deletes the row, restoring that default — which asks first unless the operator set
  `ask_before_send = false`, in which case a purge turns direct sends back on. See "Posting asks
  first, unless you turn that off". `#264 voice-send-approval`; and
* **the owner's instructions for the voice agent** — the additional instructions and his edited
  copy of the system prompt, one row holding two texts he wrote, with the prompt version the copy
  was made from. No row means the shipped prompt; the purge deletes the row. See "Instructions for
  the voice agent". `#272 voice-agent-instructions`; and
* **the tag on the voice agent's posts** — the owner's own, one row holding one short text he wrote,
  and an instant. No row means the default tag; a row holding an empty text means none; the purge
  deletes the row. See "Every post the agent makes carries the owner's tag". `#303
  voice-post-prefix`.

The first three are your own record. The cached summaries are a derived cache, bounded by the
same retention as the rest, erased by the same purge, and never filled by a read-scope token.

**Every table is bounded on write, and one of them is bounded differently on purpose.** The
"dealt with" marks have a count ceiling and **no age limit**, unlike everything else here. An age
limit would put a message you cleared last month back into your to-do list because time
passed — a lie you cannot diagnose, since nothing on the row would say why it came back — whereas
an expired summary is merely regenerated. The count bound is enough on its own here for a reason
it is not enough for a summary: this is the one table that holds nobody's words.

### Thread backend contract

Thread discovery, membership checks, message lookup, and posting go through `ChatClient`. The
browser uses `threading_supported` and `chat_provider_name` from `/api/v1/client-config`; it does
not infer capabilities or branding from a service name. Existing `[discord]` configuration keys
remain compatible with earlier deployments.

With `thread_api = "bridge"`, a compatible HTTP bridge implements these paths relative to
`discord.api_base`:

* `GET /channels/{id}/timeline?view=main|threads|flat|thread&thread_id=…&before=…&after=…&limit=…`
* `GET /channels/{id}/threads/{thread_id}/messages/{message_id}`
* `POST /channels/{id}/threads/{thread_id}/messages`

and, only once the matching setting is on, five bulk reads, each answering many channels, threads,
ids or a window of time in one request: `GET /channels/{id}/messages?since=…` (`range_reads`),
`GET /channels/{id}/messages?ids=…` (`id_reads`), `GET /heads` (`head_reads`), `GET /recent`
(`recent_many_reads`) and `GET /channels/{id}/threads?ids=…` (`thread_reads`); see
[Bulk and time-range reads](#bulk-and-time-range-reads).

Thread identifiers and pagination cursors are opaque. Each path segment is percent encoded;
neither callers nor bridges should interpret a thread as a quoted-message reference. Thread reads
and writes must verify membership in the registered parent channel, including any narrower scope
that registration imposes. Posts use the existing message body and nonce contract. Lookup and
post responses use the existing message wire format.

A thread post's response is vibe-talk's confirmation that the message was delivered, so it must be
the posted message in the parent channel. Its `thread` should name the thread posted to, but it may
be absent; vibe-talk then takes the message to be a reply in that thread, since the route posts
there or fails. A bridge can legitimately leave it out: for example, when its live event stream
stored the message before the provider confirmed the send, and the bridge answers the post (or a
retry under the same nonce) with that stored copy. A response in another channel, or naming another
thread, is refused and the post reported as unconfirmed: the bridge answered, but not for the post
vibe-talk asked for (`send-confirm-thread`).

A message wire object may carry Discord's `reactions` array, each entry
`{"emoji": {"name": "👀", "id": null}, "count": 1}` — a custom emoji has an `id`, and its `name` is
shown as text. vibe-talk reads only the name, id, and count; Discord's `me` names the bridge's own
account, which need not be the owner's, so no chip from it is marked as the owner's. An absent array
means the bridge cannot say; send `[]` for a message it knows has none. A message whose reactions
changed is a changed message, in forward reads too (`#219 emoji-reactions`).

vibe-talk's own message objects, which the page reads, carry each tally as `{"emoji": "👀",
"count": 2}`, with `"custom": true` (and a `custom_id`, where the provider has one) for a custom
emoji's name, and `"owner_reacted": true` when the provider listed the owner among those who
reacted (`#312 slack-reactions`). Absent `owner_reacted` means false.

Timeline responses follow `src/threads.rs`: messages and thread summaries are oldest first,
`has_more` pairs with `next_before`, and `has_threads` controls navigation. Message wire objects
carry an optional `thread` object with `id`, `root_message_id`, `is_root`, `reply_count`, and
`reply_count_exact`. Summary roots use the same message wire format. Discovery must finish before
claiming global chronology or exact counts; a cap or provider failure must report an error instead
of returning a plausible but incomplete flattened page. A notice can explain registration scope.
A registration narrowed to one conversation names that conversation as `thread` in main, flat,
and threads responses. Such a channel has no child threads, so vibe-talk reports no thread
navigation for it and never lists the conversation as a child of itself. Its Main is the whole
conversation: the page draws every message it is served there, the root and its replies in time
order, keeps the replies through a walk back and a reload from the device, and offers no replies
button on the root, which would only open what Main already shows. A channel with child threads
keeps a Main of roots and unthreaded messages.

**Forward reads** (`#203 incremental-refresh`). A compatible bridge may also answer
`GET /channels/{id}/timeline?view=…&thread_id=…&limit=…&after=…`. `after` is the opaque
`next_after` of an earlier response for the same channel, view, and thread; `after` and `before`
are mutually exclusive (`400`). A bridge that supports forward reads includes `next_after` (a
URL-safe string of at most 2048 characters) in every newest-page response for which it will accept
one; vibe-talk learns the capability from that field alone and never probes for it. A bridge that
omits it is read with full newest pages exactly as before.

A response to `after` carries only the entries new or changed in that view since the cursor,
oldest first, at most `limit`, and an object
`"delta": {"more": bool, "complete": bool, "deleted": [message ids], "removed_threads": [thread ids]}`.
`has_more` is `false` and `next_before` is `null`; `next_after` is required and continues the read.
`more` asks the caller to continue at once. `complete: true` promises that edits and deletions
since the cursor are included (`deleted` is channel-wide, at most 500 ids); a bridge that only sees
creations answers `complete: false` with empty lists. In the main view, the root of a thread whose
replies changed is included, because its `reply_count` changed. `thread`, `has_threads`, and
`notice` carry current values. Messages and summaries use the existing wire formats and the same
membership checks as every other timeline read. A response to `after` without `delta` is treated as
the newest page it is.

A cursor the bridge can no longer answer for — issued by an earlier process, older than the changes
it still remembers, or failing verification — gets `410` with
`{"error":"cursor_expired","message":"…"}`; vibe-talk then reads the newest page again. A malformed
cursor, or one issued for another channel, view, or thread, gets `400`. A bridge rolled back to a
version without forward reads may answer an `after` it once issued with `400`, `405`, or `501`;
vibe-talk treats that as an expired cursor too, and the newest read that follows carries no
`next_after`.

A bridge may also include `as_of`, an RFC 3339 instant up to which it knows the response is
complete, when it is serving data it could not bring up to date just now; vibe-talk passes it to
the page, which then says the service is slow instead of claiming the list is current. Absent
means "now".

**Every timeline page and every copy on it carries its version on this server's clock** (`#473
replication-c7-server-versions`). `observed_ms`, on the page and on each message, is when the read
that produced it began, in Unix milliseconds, or the instant its `as_of` says it is complete to
when that is earlier; a message from the stream carries when the read that found it began, or when
the change reached this server, and a message this server posted carries when the post was asked
for. A newest page also carries `settled_below_ms`: messages created before it were listed if they
were there, so one held from before the page's `observed_ms` that the page lacks is gone; one
created at or after it is in the unsettled band, where a provider may list a message late, and its
absence proves nothing. A page served from the message cache carries each row's own observation and
the cache's settled stretch. A step back and a delta carry no `settled_below_ms`: they prove no
absence. These are the server's own versions (the replication model's rules 2 and 4), for a client
to order two copies of a message by, rather than by when it sent the reads that brought them.

Every backend can be read forward through vibe-talk's own route, bridge or not. For one that issues
no `next_after` of its own, vibe-talk issues a generic cursor — the newest provider timestamp
served, a two-minute overlap below it, and the entries already delivered inside that overlap — and
answers `after` by reading newest pages and keeping what is newer: correct, with `complete: false`,
and no cheaper than a newest read. The direct backends answer the views one request can serve
themselves: native Discord a thread and a text channel's Main with `after=<snowflake>`, Slack a
conversation's Main and one thread with `oldest=<ts>`. Both read by creation, so they too answer
`complete: false`, and a reply does not bring its root's new count into Main until the next full
read; their thread lists, All views, and a forum's or a narrowed channel's Main use the generic
cursor. A cursor a direct backend did not issue for that view — one a bridge issued before the
channel moved to the native API, say — is answered `410 cursor_expired`, so the page reads the
newest page rather than failing every refresh with it. The page keeps its full poll on all such
channels, so edits and deletions arrive with the next poll, as before — except an edit to a reply
in Slack's All view, which waits for that thread's next full read (see "The flat view rereads
only threads that moved" in Slack's Limits); forward reads there serve live arrivals and a
return to the page.

The native backend includes accessible active and archived threads. It reads the 256
most recently active threads of a channel, and a page that may lack messages of older ones says so
in its notice. It bounds discovery at 100 pages per archived collection, retains pagination inventories for five minutes,
and bounds a timeline request at 90 seconds. Exceeding those limits returns an explicit error.
Native reply counts are marked approximate because older provider counters may be capped. An
expired cursor reloads the newest history with a fresh continuation. Forum and media channel Main
views show thread roots; open a thread to post in these thread-only containers.

The native backend looks several messages up by id itself (speech preparation of a thread, a
thread summary's parts, a message by id): ids near each other are one `after=` page from the
oldest asked, and the thread is checked once for all of them, so eight replies of a thread cost two
requests rather than sixteen. The page's stretch runs from the oldest id asked to the newest row
the page returned, however short the page: Discord answers an empty history to a bot without Read
Message History, so a short page is never taken for the end of the thread. An id past that stretch
is one request of its own; a message is reported gone only when it falls inside the stretch or
Discord answers Unknown Message (code 10008), and a thread's root, which may live in the parent
channel, is never reported gone by a page of its replies.

It also reads the newest message of several channels at once from Discord's own channel lists
(`ChatClient::channel_heads`, remote-ops-audit W12): a channel's `last_message_id`, from
`GET /guilds/{guild}/channels`, one request per server for every configured channel of it. Which
server a channel belongs to is learned the first time, from `GET /channels/{id}`, which is also
that channel's head, so the first head read costs a request per channel and every later one a
request per server. A channel missing from its server's list, and a thread, which no server list
holds, are read on their own; a forum or media channel has no message list of its own and gets no
head, and neither does a channel object that leaves `last_message_id` out (only `null` says a
channel has no messages). `last_message_id` moves only when a message is added, never on an edit or a delete, so a
Discord head is used only by the live poller, which reads only additions (see
[Channel heads](#channel-heads)).

### A bridge's recent read through Flat

**The problem.** Every read of a channel's most recent messages — the digest, the to-do list, a
summary's context, read-aloud, and above all the voice catch-up `recent_activity` — goes to
`GET /channels/{id}/messages`. A bridge that answers that by running a provider command takes
about two seconds per channel, one channel at a time. The same bridge answers the newest page of
its Flat view (`/timeline?view=flat`) from a copy of the channel it keeps current, in
milliseconds, and both list every message, replies included, under the same ids.

**What you get.** `recent_view = "flat"` (in `[discord]`, or on a `[[providers]]` entry of kind
`discord`, only with `thread_api = "bridge"`) answers those reads from the newest Flat page of the
same size instead, shaped exactly like a `/messages` window: oldest first, each message once, the
newest `limit` of them. When the bridge says its copy is complete only up to an earlier instant
(`as_of`), vibe-talk says so everywhere that read goes: `GET /api/v1/channels/{id}/messages`
carries the same optional `as_of`; `digest_channel` and `recent_activity` say `AS OF <how long
ago> (exact <instant>)` and that newer messages may be missing; and the window held for catch-ups
counts its age from `as_of`, so it never displaces a window whose picture is newer. The default,
`messages`, reads `/messages` exactly as before. Neither setting touches the timeline route the
page reads.

**Check it first.** `recent_view_shadow = true` (with `recent_view = "messages"`) keeps answering
from `/messages` and checks those reads against later reads of the newest Flat page of the same
size, when and how often as described below. Over the stretch both reads cover — from the newer of
their oldest messages, or the channel's start for a read that came back short, up to the newest
message `/messages` returned — it counts, per channel, messages only one of the two listed
(`id_mismatches`) and messages both listed with different text (`hash_mismatches`, by the same
content hash the summary cache uses). A Flat message newer than everything `/messages` returned
arrived after that read and is not counted, and nothing is compared beside an empty `/messages`
read. An edit or a delete that lands between the two reads is counted like any other mismatch, so
two more counts help explain one: `stale`, a Flat page the bridge labelled with `as_of`, and
`raced`, a comparison across which the live feed reported an edit or a delete in that channel
(always zero without a live feed). The counts are in memory, reset on restart, and appear in
`GET /api/v1/diagnostics` as `recent_view_shadow` — see
[Asking the server what is wrong](#asking-the-server-what-is-wrong). One `info` log line per
comparison that found a difference carries the counts; a `debug` line names the message ids, never
their text. Turn `recent_view = "flat"` on once a day of shadowing shows none, or only ones you can
explain; the setting refuses `recent_view_shadow` beside it.

**What the shadow costs the reads it checks.** A Flat read is not free for a bridge, and it may not
wait its turn there. The bridge this was built against runs every provider command through one slot
and serves a Flat read as one a reader is waiting for, ahead of `/messages`. When its copy of the
channel is a few minutes old it first brings the copy forward, one provider command of about two
seconds; when it holds no copy — the first read of a channel after a quiet spell or a restart of the
bridge — it scans the whole channel, for up to 50 seconds. Either way it stops the `/messages` read
that holds the slot, runs it again afterwards, and goes ahead of every one waiting. So the checks
wait: they run one at a time, from one queue across every channel, each only once no recent read
has run for three seconds. A channel has at most one read waiting — a newer read of it takes its
place — and a read that has waited more than two minutes is dropped, since a Flat read that late
would count every edit and delete in between; both count as `skipped`, as does a read the storage
purge drops, since a waiting read holds the text it read. That makes a collision unlikely, not
impossible. A recent read that starts while a check is making the bridge bring its copy forward
still waits for it, so while the shadow is on, expect a catch-up or a `digest_channel` soon after
a quiet spell or a bridge restart to be slower, by as much as that scan. Once checked, a channel's
copy is kept current by the bridge in the background through the same slot, at the priority of
`/messages` itself: nothing is stopped for that work, but a read can queue behind it.

What it does not do: a Flat page the bridge cannot build (a channel past its copy's size limits)
fails the read rather than falling back to `/messages`, and a bridge copy that is cold is built on
the first read, which can take far longer than `/messages`. Shadowing first shows both. With
`recent_view = "flat"`, every read of a channel's newest messages goes to Flat, not only the ones
above: the channel probe at startup and in `GET /api/v1/diagnostics`, the first read of a live poll,
the check of a channel's newest message when upstream unread clearing starts or is run now, and
`find_message`. Those carry no `as_of`; neither do the to-do list or the JSON of `/digest` and
`/activity`. A cold copy can take a diagnostics probe past its 20-second budget.

### Bulk and time-range reads

**The problem.** Most reads this server makes upstream are one per channel, per thread or per
message. Against a slow or rate-limited service, a voice warm-up of five channels is five reads,
naming twenty threads that fell due is twenty, preparing eight replies of a thread for speech is
eight, and a count since an instant walks back a hundred messages at a time from the newest until
it passes the instant. Wherever a provider can answer in bulk (a window of time, several channels,
several threads or several ids in one request) this server now asks it to, but for several threads,
which nothing reads at once yet (see [Reads of several threads](#reads-of-several-threads)), and the
cost is counted in upstream calls, not in messages (remote-ops-audit W10 to W14).

**Five reads, each with a default that is today's.** Each is a `ChatClient` method whose default
body is exactly the reads this server made before, at exactly their cost, so a provider that does
not implement one answers as it always did. `ReadCaps` says, per channel, whether each answer is
`Native` (the provider's own, cheaper) or `Emulated` (the default); a caller that would use a read
only because it is cheap uses it only where it is native.

| Read | What it answers | The default (emulated) | Who uses it |
|---|---|---|---|
| `fetch_range` | the messages created in `[since, until)`, oldest first, from whichever end of the window the caller asks, a step at a time with the provider's own cursor; `exhausted` only where the provider proved the window holds no more | one `fetch_page` from the window's edge (after the millisecond before `since`, or before `until`), trimmed to the window, never exhausted; when messages of the millisecond before `since` took places in a full page, as many more after it | `/page` through a span; `/count` since an instant, only where native (elsewhere it walks back as before) |
| `fetch_messages` | one answer per id: found, proved absent, or not seen | in a thread, one `fetch_thread_message` per id, four at a time; otherwise one recent window, searched | speech preparation of a thread, a thread summary's parts, a message by id (the page's and the `read_message` tool's), the check of a message before an upstream read mark, only where native |
| `channel_heads` | each channel's newest message id and instant, its latest activity, and where the provider can vouch for it, an instant since which nothing changed | one one-message `fetch_recent` per channel | the live poller, only where native; a voice catch-up or warm-up, only where native and vouching for edits and deletes; the probe and diagnostics check it |
| `fetch_recent_many` | each channel's newest messages, optionally only those since an instant | one `fetch_recent_dated` per channel, four at a time | a voice catch-up or warm-up, only where native |
| `fetch_threads` | each thread's newest page, or only the messages added after an instant | one thread view `fetch_timeline` per thread, two at a time | nothing yet: thread naming reads each thread at its own turn (see [Reads of several threads](#reads-of-several-threads)) |

The sections below say what each one means in detail: [A bridge's range reads](#a-bridges-range-reads),
[A bridge's lookups by id](#a-bridges-lookups-by-id), [Channel heads](#channel-heads),
[Recent reads of several channels](#recent-reads-of-several-channels) and
[Reads of several threads](#reads-of-several-threads).

**Which providers answer natively.**

| Read | Slack | Discord (`thread_api = "native"`) | A bridge (`thread_api = "bridge"`) |
|---|---|---|---|
| `fetch_range` | native: `conversations.history` or `conversations.replies` pinned to the window with `oldest`, `latest` and `inclusive`, following Slack's cursor, 20 rows a call | emulated: `after=` from the window's start is already a call per 100 rows | native with `range_reads` |
| `fetch_messages` | native: a call per run of timestamps | native: one `after=` page for ids near each other, the thread checked once | native with `id_reads` |
| `channel_heads` | emulated: no Slack call answers several conversations | native: each server's channel list, a call per server; additions only | native with `head_reads`; may vouch for edits and deletes |
| `fetch_recent_many` | emulated | emulated | native with `recent_many_reads` |
| `fetch_threads` | native: one `conversations.replies` window per thread instead of two calls; after an instant, no replies read for a thread whose root's `latest_reply` did not move | native: the parent read once for all threads instead of once each; after an instant, a thread whose `last_message_id` did not move costs only its check, and one that does not say it is read as moved | native with `thread_reads` |

**What a bridge must serve, and the setting that turns each on.** A bridge advertises nothing:
each request is off until the operator turns its setting on for that provider (`[discord]`, or a
`[[providers]]` entry of kind `discord`, only with `thread_api = "bridge"`; refused anywhere else).
With a setting off, the bridge is read exactly as before. With it on and a bridge that does not
serve the request (an adapter rolled back to a version without it, say), every read falls back to
the read it made before, at the cost of the wasted request, and never fails or answers less for
it. A range read or a lookup by id that the bridge answers `404`, `405` or `501`, or with the plain
message list `/messages` answers, is made exactly as it is with the setting off; the bridge is then
not asked for that read again for ten minutes, during which diagnostics show it `emulated` and a
warning names the setting in the log. When the read made instead fails too (a `404` for a channel
or a thread the bridge does not know, say), that failure is the answer, as it always was, and
nothing is remembered. A head read, a read of several channels or of several threads that the
bridge does not serve reads each channel or thread as before. All five are `GET` requests relative
to `discord.api_base`, with the bot token, answering JSON in the message and timeline wire formats
the other endpoints use:

| Setting | Request | Answer | Exhaustive, or not | `as_of` |
|---|---|---|---|---|
| `range_reads` | `/channels/{id}/messages?since=&until=&order=oldest\|newest&limit=&cursor=` (RFC 3339 instants, `until` absent for now, `limit` 1 to 200) | `{"messages", "next", "exhausted", "as_of"}` | `exhausted: true` only when the bridge KNOWS the window holds nothing more in that direction, and never beside a `next`; a short answer is not exhaustion | present: `/page` and `/count` make the read they made without the setting |
| `id_reads` | `/channels/{id}/messages?ids=…&ids=…&thread=` (at most 50 ids) | `{"messages", "missing", "as_of"}` | `missing` only for ids the service SAID do not exist; an id neither found nor missing is looked up on its own | present: vibe-talk trusts none of the answer and looks every id up on its own |
| `head_reads` | `/heads?channels=…&channels=…` (at most 50) | `{"heads": [{"channel", "newest_id", "newest_at", "activity_at", "unchanged_since", "as_of"}]}` | `newest_id` required, `null` only for a channel with no messages; `unchanged_since` only while the bridge's own feed has seen every creation, edit and delete since that instant; a channel left out, or a head without `newest_id`, is read as before | present: nothing is done on that head |
| `recent_many_reads` | `/recent?channels=…&limit=&since=` (at most 50 channels, `limit` 1 to 100) | `{"recent": [{"channel", "messages", "exhausted", "as_of"}]}` | never fewer messages than `/messages?limit=` would answer now; `exhausted` only when they reach back to the channel's first message; a channel left out is read as before | present: that channel is read again on its own |
| `thread_reads` | `/channels/{id}/threads?ids=…&ids=…&limit=` (at most 50) | `{"threads": [{"thread_id", "page"}]}` | each `page` exactly what the thread view of that thread would answer now; a thread left out is read on its own | a page with one: that thread is read on its own |

A bridge that keeps a copy of its channels current from its service's live feed (the Google Chat
bridge adapter is the case in mind) can answer every one of these from that copy without asking its
service at all, as long as it says `as_of` the moment the copy stops being current. Each request's
own section gives the full shape and every rule.

**What a native answer may never do.** These are why every caller above falls back to today's read
rather than trust an answer it cannot vouch for:

* **Never infer exhaustion from a short page.** Only `exhausted` (Slack's `has_more: false`, a
  bridge's own word) says a window or a channel ends; a count is exact only then.
* **Never serve anything older than today's read would.** An answer from a copy that was not
  current (`as_of`) is read again the way it was before, never kept or named from.
* **Edits and deletes must still be seen.** A head whose newest id has not moved proves only that
  nothing was added, so it gates the live poller (which reads only additions) and nothing else; only
  a head with `unchanged_since` lets a catch-up keep a held window, and a delta of additions after an
  instant is never taken for a whole thread.
* **Correctness before savings.** Where a native answer leaves a channel, a thread or an id out,
  that one is read as before.

**Telling native from emulated.** `GET /api/v1/diagnostics` shows both, per provider, in its
`upstream` section (see [How long upstream takes](#how-long-upstream-takes)): `reads` says which of
the five the provider answers natively, a native read is timed under its own name while an emulated
one is timed as the reads it is made of, and every operation row says how many upstream requests it
sent (`calls`). The same three heads are `channel_heads count 1, calls 1` from a provider that reads
heads itself and `fetch_recent count 3, calls 3` from one that does not.

### A bridge's range reads

**The problem.** A walk through a span of time (`/page` with `since`) and a count since an instant
(`/count` with `since` or `hours`) read a bridge with Discord's `GET /channels/{id}/messages`: a
page `after` an id minted from `since`, trimmed to the span afterwards, or a walk back a hundred
messages at a time from the newest until it passes `since`. A bridge that holds a copy of the
channel, or can ask its service for a window by creation time, could answer the window itself in
one request, and say whether it is complete.

**What you get.** `range_reads = true` (in `[discord]`, or on a `[[providers]]` entry of kind
`discord`, only with `thread_api = "bridge"`; off by default, refused anywhere else) reads those
spans with the request below. A count since an instant then reads only the window, newest first,
and is exact only when the bridge says the window is exhausted. With it off, the bridge is read
exactly as before. Turn it on only for a bridge that implements this request. One that does not
answers it `404`, `405` or `501`, or with a plain message list, which vibe-talk never mistakes for
the span: `/page` and `/count` then make the read they make with the setting off, and the bridge is
not asked for a range read again for ten minutes.

**The request.** `GET /channels/{id}/messages?since=…&until=…&order=oldest|newest&limit=…&cursor=…`

* `since` and `until` are RFC 3339 instants: the window is every message of the channel's own
  timeline (as `/messages` lists it) created at or after `since` and before `until`. `until` is
  absent for a window that runs to now.
* `order=oldest` asks for the window's oldest messages, `order=newest` for its newest.
* `limit` is 1 to 200. A bridge may answer fewer, as long as `next` and `exhausted` say so.
* `cursor` is the `next` of an earlier answer for the same channel, window and order, absent on the
  first request. A cursor the bridge cannot continue is `400`.

**The answer** is an object:

```json
{"messages": [ … ], "next": "opaque or null", "exhausted": false, "as_of": "2026-10-13T12:00:00Z"}
```

* `messages`: at most `limit`, oldest first, every one inside the window, in the message wire
  format `/messages` uses: the oldest of the window for `order=oldest`, the newest for
  `order=newest`.
* `next`: where the next request continues, in the same order (a string of at most 2048
  characters), or `null` when there is nowhere further to go.
* `exhausted`: `true` only when the bridge KNOWS the window holds nothing beyond these messages in
  that direction. A short answer is not exhaustion; vibe-talk never infers it from one, and an
  answer that is `exhausted` and still gives a `next` is refused. A step of `/page` that comes back
  empty and not exhausted is continued on its `next`, up to three range reads in all; one that
  still leaves no message to resume after (no `next`, the third read empty too, or a newest message
  whose instant cannot be read) is the read `/page` makes without `range_reads`, answered exactly
  as that read always answered it. So a range read never ends a walk on a step the bridge did not
  say ends it; that read, as before, ends it on an empty page of `/messages?after=`. A step
  resumed from a `next_since` that names a message asks from that message's instant, for one more
  than it would otherwise, and leaves out that message and any before it in the same millisecond,
  so a bridge may end a step anywhere, between two messages of one millisecond included.
* `as_of` (optional): as on a timeline read, the instant up to which the bridge knows its answer is
  complete when it could not bring its copy up to date. Absent means now. vibe-talk never answers
  from such a window: `/page` and `/count` then make the read they made without `range_reads`, so
  an `as_of` costs a wasted request rather than an older answer. Answer from a copy only while it is
  current, for example while the bridge's live feed of the channel is healthy.

A bridge can serve it with its service's own creation-time filters, or from its copy of the
channel. vibe-talk reads `/page` through a span and `/count` since an instant this way; every other
read is unchanged.

### A bridge's lookups by id

**The problem.** Preparing a thread's messages for speech, summarising a row of a thread, checking
a message before an upstream read mark and looking up one message read a bridge one message at a
time: `GET /channels/{id}/threads/{thread_id}/messages/{message_id}` per message, and for a message
of the channel's own timeline the whole recent window. A bridge that holds a copy of the channel,
or a cache of the messages it has served, could answer every id at once, often without asking its
service at all.

**What you get.** `id_reads = true` (in `[discord]`, or on a `[[providers]]` entry of kind
`discord`, only with `thread_api = "bridge"`; off by default, refused anywhere else) asks for every
message a caller needs in one request. Preparing eight messages of a thread is one request where it
was eight. A message the bridge does not mention is looked up one at a time, as before, so nothing
is lost to a bridge that answers only part of a lookup. With it off, the bridge is read exactly as
before. Turn it on only for a bridge that implements this request. One that does not answers it
`404`, `405` or `501`, or with a plain message list, which vibe-talk never mistakes for the ones
asked for: the messages are then looked up as they are with the setting off, and the bridge is not
asked for a lookup by id again for ten minutes.

**The request.** `GET /channels/{id}/messages?ids=…&ids=…&thread=…`

* `ids` is repeated, once per message, at most 50 times; a longer lookup is several requests. Ids
  are opaque and never joined, so they may hold any character.
* `thread` is present only for a lookup inside one thread: every message answered must be in it.
  Without `thread`, the ids are looked up among the channel's own timeline, as `/messages` lists
  it.

**The answer** is an object:

```json
{"messages": [ … ], "missing": ["id", …], "as_of": "2026-10-13T12:00:00Z"}
```

* `messages`: the messages found, each once, in the message wire format `/messages` uses, each one
  asked for and in the channel (and thread) asked about. Order does not matter.
* `missing`: the ids the bridge KNOWS do not exist there now, because its service said so. An id
  that is neither found nor missing is fine: vibe-talk looks it up on its own. Never list an id
  merely because a copy or a cache did not have it.
* `as_of` (optional): present only when the answer came from a copy the bridge could not bring up
  to date. vibe-talk then trusts none of it, neither the text (an edit since would be lost) nor
  `missing` (a deletion is not proved by an old copy), and looks every id up on its own. Absent
  means now: answer from a copy only while it is current, for example while the bridge's live feed
  of the channel is healthy.

A message named in `missing` is reported gone to whoever asked (a summary of it is a 404, an
upstream read mark through it is refused), so `missing` must be the service's word, not a guess.

### Channel heads

**The problem.** Several things this server does only need to know whether a channel MOVED: the
live poller reads every channel every tick to find nothing new in most of them, and a voice
catch-up reads every channel whose held copy is older than its reuse period, whether or not
anything was said there since. Each of those is one upstream read per channel.

**What a head is.** `ChatClient::channel_heads(channels)` answers, per channel, the id and instant
of its newest message, and where the provider knows them, its latest activity (thread replies
included), an instant after which it KNOWS nothing in the channel changed (`unchanged_since`), and
`as_of` when it answered from a copy it could not bring up to date. One answer per channel, in the
order asked, a failure in its own place; the router asks each provider once for its own channels.

**Who answers it natively.** Discord itself (`thread_api = "native"`), from its server channel
lists, one request per server (see the native backend above), and a bridge configured with
`head_reads`, one request for every channel (see
[A bridge's channel heads](#a-bridges-channel-heads)). Every other provider answers with
the trait's default, one read of one message per channel, which costs exactly what reading each
channel did, and says so (`ReadCaps::heads` is emulated); Slack is one of them, since no Slack call
answers the newest message of several conversations. A caller that would use heads only because
they are cheap asks only a provider that reads them natively.

**What a head can prove, and what it cannot.** A newest id that has not moved proves that nothing
was ADDED. It does not prove that nothing was edited or deleted: Discord's `last_message_id` moves
only on additions. Only `unchanged_since` vouches for edits and deletes too, so nothing that must
see them acts on a head without it, and nothing acts on a head with an `as_of`.

**The live poller.** On each full pass over a provider that reads heads natively, the poller asks
for the heads of every channel it has already seeded and that is neither failing nor behind its
page ceiling, in one call, and skips the page of a channel whose newest message is not newer than
its cursor. A tick reads only what is newer than the cursor, so a skip hides nothing the tick would
have seen. Ten quiet channels on Discord cost one request per server a tick instead of ten pages. A
head that failed, came from an older copy (`as_of`), names an id the poller cannot compare, or does
not say the channel's newest message at all (a bridge head without `newest_id`, a Discord channel
object without `last_message_id`) is read as before, since only an explicit `null` says a channel
has no messages. Every channel of a provider whose heads are emulated (Slack, a bridge without
`head_reads`) is read as before too: the poller never asks such a provider for heads. A hinted
read is never gated, since the hint says something changed.

**The startup probe and diagnostics.** A head cannot stand in for the probe's one-message read:
it does not show that the bot may read the channel's history, nor that messages arrive with their
content. So both still read every channel, and for each provider that reads heads natively they
also check the head read itself, in one call: diagnostics as a `discord.heads` row, startup as a
log line (in the background, and not when the probe is skipped). That is where a bridge with
`head_reads` that does not serve `/heads` shows up; the poller and a catch-up survive it by reading
every channel as before, at the cost of a wasted head read each time. A provider whose heads are
emulated is not asked.

**A voice catch-up, and a call start's warm-up.** A channel whose held window is past its reuse
period is read again, as before, unless its provider reads heads natively AND its heads can vouch
for edits and deletes (a bridge with `head_reads`; never Discord, never an emulated provider). For
those channels, every other read is started first, then one head read asks about all of them,
within one second, and a channel is kept rather than read when its head is current and its
`unchanged_since` is at least two minutes (the clock margin) before the held window was read: the
head then proves nothing in the channel was created, edited or deleted since. A kept window counts
as read now and is answered as current. A head that is late, failed, stale, or says the channel
changed later than that sends the channel to be read, so an edit or a delete is seen exactly as
before. Five quiet bridge channels past their reuse period cost one head request instead of five
reads, and a catch-up after one channel changed costs one head request and one read. A warm-up
asks the same question in the background and returns at once.

### A bridge's channel heads

**The problem.** A bridge is asked for each channel's newest messages one channel at a time, and a
bridge in front of a slow service may spend a service call on each. A bridge that keeps its
channels current from its own live feed already knows, without asking its service, what each
channel's newest message is and whether anything changed there since a given moment.

**What you get.** `head_reads = true` (in `[discord]`, or on a `[[providers]]` entry of kind
`discord`, only with `thread_api = "bridge"`; off by default, refused anywhere else) asks the bridge
for the heads of several channels in one request, and lets the callers in
[Channel heads](#channel-heads) use them. With it off, the bridge is read exactly as before. Turn it
on only for a bridge that implements this request: one that does not answers it with an error or a
message list, which vibe-talk refuses as an answer it cannot read, and then reads each channel as
it would have without heads.

**The request.** `GET /heads?channels=…&channels=…`

* `channels` is repeated, once per channel, at most 50 times; a longer list is several requests.
  Ids are opaque and never joined, so they may hold any character.

**The answer** is an object:

```json
{"heads": [{"channel": "id", "newest_id": "…", "newest_at": "2026-10-13T11:59:00Z",
            "activity_at": "2026-10-13T12:00:00Z", "unchanged_since": "2026-10-13T12:00:00Z",
            "as_of": null}]}
```

* One head per channel the bridge can answer for, in any order, each channel asked about and
  answered once. A channel the bridge leaves out is fine: vibe-talk reads that one as before.
* `newest_id` (required): the id of the channel's newest message, as `GET /channels/{id}/messages`
  lists it (the list `after=` walks forward), or `null` only when the channel has no messages. A
  bridge that cannot say which message is newest (one that answers heads from a list of spaces
  that gives only their last activity, say) leaves the channel out, or gives a head without
  `newest_id`: either way, that head gates nothing, and the channel is read as before. A
  missing `newest_id` is never read as `null`, because `null` lets the live poller skip the
  channel's page.
* `newest_at` (optional): when that message was created, RFC 3339.
* `activity_at` (optional): the latest activity in the channel, thread replies included.
* `unchanged_since` (optional): an instant after which the bridge KNOWS nothing in the channel
  changed: no message created, edited or deleted, a thread reply included. Give it only while the
  bridge's own feed of the channel has seen every change since that instant (for example, the
  newest change its feed saw, or the moment the feed started, whichever is later); leave it out
  when it cannot vouch for that. It is what lets a voice catch-up keep a held copy of the channel
  instead of reading it again, so an `unchanged_since` that is wrong hides a change.
* `as_of` (optional): present only when the head came from a copy the bridge could not bring up to
  date; vibe-talk then acts on nothing in it. Absent means now.

Every field but `channel` and `newest_id` may be absent or `null`; an unknown field is ignored. A
head without `newest_id` is no head: nothing else it says (`unchanged_since` included) is acted
on, and its channel is read as before, while the other heads of the answer stand. Anything else
that cannot be read fails the request, and vibe-talk reads its channels as before.

### Recent reads of several channels

**The problem.** A voice catch-up and a call start's warm-up read the newest messages of every
channel whose held copy is past its reuse period, one upstream read per channel. Behind a bridge
that runs one service command at a time, five channels are five reads in series.

**What it is.** `ChatClient::fetch_recent_many(asks)` reads the newest messages of several channels
at once: per channel, how many (`limit`) and optionally only those created since an instant
(`since`). Each answer is what a recent read of that one channel would answer, less any message
created before `since` (a message whose instant cannot be read is kept, and an answer that lost a
message to the trim never claims to reach back to the channel's first message). One answer per
channel, in the order asked, a failure in its own place; the router asks each provider once for its
own channels.

**Who answers it natively.** A bridge configured with `recent_many_reads`, one request for every
channel (see [A bridge's recent reads of several channels](#a-bridges-recent-reads-of-several-channels)).
Every other provider answers with the trait's default, one recent read per channel, at most four in
flight, which costs exactly what reading each channel did, and says so
(`ReadCaps::many_channels` is emulated). Discord itself and Slack are among them: neither has a
call that reads several channels at once. A caller that would gather its reads into one only to
save calls gathers them only for a provider that reads them natively.

**A voice catch-up, and a call start's warm-up.** Of the channels a catch-up or a warm-up reads
again, those of a provider that reads several channels natively are read together: one call for
all of that provider's channels, holding one of its four refresh permits, in place of a read of
each. Each channel's held window is then kept exactly as its own read would have kept it, with
every push that arrived while the call ran applied on top, and a second catch-up while it runs
waits for it rather than asking again. A channel that call does not answer for (one the provider
left out, or every channel of a call that failed) and a channel it answered from a copy older than
now (`as_of`) are then read on their own, exactly as before, so an older copy never stands in for
the read this server would have made, at the cost of the wasted call. Every other provider's
channels are read one by one, as before. When a provider also reads heads natively (see
[Channel heads](#channel-heads)), the channels its heads do not let a catch-up keep are the ones
read together. Five bridge channels past their reuse period cost one request instead of five
reads, and with `head_reads` too, a catch-up after one channel changed costs one head request and
one read. A read of several channels is not checked by `recent_view_shadow`, which compares
`/messages` with Flat; the shadow does wait for it, as for any recent read.

### A bridge's recent reads of several channels

**The problem.** A bridge is asked for each channel's newest messages one channel at a time,
`GET /channels/{id}/messages?limit=…` each, and a bridge in front of a slow service may spend a
service call on each. A bridge that keeps its channels current from its own live feed can answer
all of them at once, often without asking its service at all.

**What you get.** `recent_many_reads = true` (in `[discord]`, or on a `[[providers]]` entry of kind
`discord`, only with `thread_api = "bridge"`; off by default, refused anywhere else) asks the bridge
for the newest messages of several channels in one request, and lets the callers in
[Recent reads of several channels](#recent-reads-of-several-channels) use it. With it off, the
bridge is read exactly as before. Turn it on only for a bridge that implements this request: one
that does not answers it with an error or a message list, which vibe-talk refuses as an answer it
cannot read, and then reads each channel as it would have without it.

**The request.** `GET /recent?channels=…&channels=…&limit=…&since=…`

* `channels` is repeated, once per channel, at most 50 times; a longer list is several requests.
  Ids are opaque and never joined, so they may hold any character.
* `limit` is 1 to 100: how many of each channel's newest messages, as `/messages?limit=` takes it.
* `since` (optional) is an RFC 3339 instant: only messages created at or after it. Channels asked
  with a different `limit` or `since` are a request each.

**The answer** is an object:

```json
{"recent": [{"channel": "id", "messages": [ … ], "exhausted": false, "as_of": null}]}
```

* One entry per channel the bridge can answer for, in any order, each channel asked about and
  answered once. A channel the bridge leaves out is fine: vibe-talk reads that one as before.
* `messages`: the channel's newest messages, at most `limit`, exactly the list
  `GET /channels/{id}/messages?limit=` would give now (thread replies included where that list has
  them), in the message wire format `/messages` uses, each message once, every one's `channel_id`
  the channel asked about. Order does not matter; vibe-talk sorts them oldest first. vibe-talk keeps
  only the newest `limit`, and drops any created before `since`. Never answer fewer than
  `/messages` would: a catch-up takes a list shorter than `limit` to be the whole channel, exactly
  as it takes a short `/messages` answer, so a copy that does not reach back far enough must leave
  the channel out (vibe-talk then reads it on its own) rather than answer what it has.
* `exhausted` (optional): `true` only when the bridge KNOWS these messages reach back to the
  channel's first message. A short list is not that; vibe-talk never infers it from one.
* `as_of` (optional): present only when the answer came from a copy the bridge could not bring up
  to date, as on a timeline read. Absent means now: answer from a copy only while it is current,
  for example while the bridge's live feed of the channel is healthy. A catch-up does not keep a
  channel answered with `as_of`: it reads that channel again on its own, as it would have without
  this request, so an `as_of` costs a wasted request rather than an older answer.

Every field but `channel` and `messages` may be absent or `null`; an unknown field is ignored;
anything else that cannot be read fails the request, and vibe-talk reads its channels as before.

### Reads of several threads

**The problem.** Naming the threads that fell due (see [Thread names](#thread-names)) reads each
thread's newest page through the thread view, one upstream read per thread, so a channel whose
twenty threads fell due at once is twenty reads, each of which may itself be several calls.

**Who reads it.** Nothing yet. Thread naming, the case it was made for, still reads one thread at a
time, and has to: each thread is named only from a read made at its own turn, and a channel is read
for naming at most once per `summaries.thread_naming_interval_seconds` (`#286 naming-budget`). No
two threads of a channel ever have their turn at the same moment, so one read of several would name
every thread but the first from a read made before its turn. The method, each provider's answer to
it, and the bridge's `thread_reads` request below are in place for a caller that wants several
threads at once; until one exists, turning `thread_reads` on changes no read this server makes.

**What it is.** `ChatClient::fetch_threads(channel, asks)` reads several threads of one channel at
once: per thread, how many messages (`limit`) and optionally only those created after an instant
(`newer_than`). Without `newer_than` the answer is what the thread view's newest page of that size
answers. With it, the answer holds only the messages created after the instant (a message whose
instant cannot be read is kept), and it is a delta of additions, never a whole thread: its
`delta.complete` is false and `delta.deleted` empty, so a message it leaves out is unchanged as far
as it says, never deleted; an edit or a delete of an older message is not in it; and it carries no
cursor and no `has_more`. Nothing may prune, stamp as complete or tombstone on such an answer.
`delta.more` is true when more than `limit` messages may be newer than the instant and the answer
does not hold them all. Its thread summary may leave the root out when the root is not newer than
the instant. One answer per thread, in the order asked, a failure in its own place; the
router asks the channel's own provider.

**Who answers it natively.** A bridge configured with `thread_reads`, one request for every thread
(see [A bridge's reads of several threads](#a-bridges-reads-of-several-threads)). Discord itself
(`thread_api = "native"`), which has no read of several threads but reads each thread for less:
every thread is still checked against the channel and read on its own, two at a time, but the
parent channel is read once for all of them rather than once per thread (three requests a thread
instead of the thread view's four), and after an instant a thread whose `last_message_id` has not
moved (or is `null`) costs that check alone, one that moved, or whose object leaves
`last_message_id` out, one `after=` read more, and a root is read only when it is itself newer than
the instant. Slack, which has no read of several threads either: a
thread's newest page is one `conversations.replies` window read, its root the first message of it,
where the thread view reads the root first and then the window (one call a thread of up to a page
instead of two; a longer thread is read by the thread view, as before); and after an instant the
roots come from one `conversations.history` page shared by every thread asked about (never more
pages than reading each root would cost), a thread whose root's `latest_reply` is not after the
instant costs no read of its replies, and one that moved costs one `conversations.replies` read
with `oldest` at the instant. Slack reads a root there by the very rule its flat view uses to
reread only the threads that moved, so a root with replies and no `latest_reply` is read; and a
newest page settles what the flat view holds for that thread as the thread view's read does, so an
edited reply it shows reaches the flat view's next read. A channel narrowed to one Slack thread is
read by the default. Every other provider answers with the trait's default, one thread view read
per thread, at most two in flight, which costs exactly what reading each thread did, and says so
(`ReadCaps::many_threads` is emulated). A caller that would gather its thread reads into one only
to save calls gathers them only for a provider that reads them natively.

### A bridge's reads of several threads

**The problem.** A bridge is asked for each thread's newest messages one thread at a time,
`GET /channels/{id}/timeline?view=thread&thread_id=…&limit=…` each, and naming the threads that
fell due asks for every one of them. A bridge that keeps a copy of the channel can answer every
thread of it from that one copy, often without asking its service at all.

**What you get.** `thread_reads = true` (in `[discord]`, or on a `[[providers]]` entry of kind
`discord`, only with `thread_api = "bridge"`; off by default, refused anywhere else) asks the bridge
for the newest messages of several threads of one channel in one request, for a caller of
[Reads of several threads](#reads-of-several-threads) (none reads it yet; see there). With it off,
the bridge is read exactly as before. Turn it on only for a bridge that implements this request:
one that does not answers it with an error or something other than the answer below, which
vibe-talk refuses as an answer it cannot read, and then reads each thread as it would have without
it.

**The request.** `GET /channels/{id}/threads?ids=…&ids=…&limit=…`

* `ids` is repeated, once per thread, at most 50 times; a longer list is several requests. Thread
  ids are opaque and never joined, so they may hold any character.
* `limit` is at least 1: how many of each thread's newest messages, as the thread view's `limit`
  takes it. Threads asked with a different `limit` are a request each.

**The answer** is an object:

```json
{"threads": [{"thread_id": "id", "page": { … }}]}
```

* One entry per thread the bridge can answer for, in any order, each thread asked about and
  answered once. A thread the bridge leaves out is fine: vibe-talk reads that one on its own, as
  before. Leave a thread out rather than answer one you cannot verify belongs to the channel.
* `page`: exactly what `GET /channels/{id}/timeline?view=thread&thread_id=…&limit=…` would answer
  now for that thread, in the timeline wire format and under the same rules: the thread's newest
  messages, oldest first, each in that thread and that channel; its summary as `thread`; and
  `has_more` with `next_before`. No `next_after` and no `delta`: this is not a forward read.
* A page may carry `as_of`, as a timeline read may, when it came from a copy the bridge could not
  bring up to date. A caller does not take such a page for now: it reads that thread on its own
  instead, as it reads one left out, so an `as_of` costs a wasted entry rather than an older
  answer. Absent means now: answer from a copy only while it is current, for example while the
  bridge's live feed of the channel is healthy.

vibe-talk never sends a time bound with this request: a caller that wants only the messages newer
than an instant has each page cut to them here, and such an answer is never taken for the whole
thread (see [Reads of several threads](#reads-of-several-threads)). An unknown field is ignored;
anything else that cannot be read fails the request, and vibe-talk reads its threads as before.

### Local read state is ours; upstream read state is an optional provider capability

Discord does not share read state with bots. There is no ack route a bot may call, no read-state
field on the channel object a bot can see, and no `read_state` in the gateway `READY` payload for
a bot user (this is what issue #61 `unread-status` established). So the read marks here are
vibe-talk's own record, and the rule is stated once rather than left to be inferred:

* **No sync-in.** Marking a channel read in the Discord app changes nothing here.
* **No sync-back.** Marking a channel read here acks nothing and posts nothing; the Discord app's
  unread badge does not move.

Anything that shows a read mark to a person has to say that, because "read" already means
something else to a Discord user.

A compatible provider bridge may also implement `POST /channels` with
`{"source":"...","label":"..."}`. Its JSON response has required path-safe string `id` and
boolean `created` fields plus an optional boolean `writable` field, for example
`{"id":"path-safe-stable-id","created":true,"writable":true}`. `created` is `false` when the
bridge reused an existing registration. `writable` defaults to `false` when omitted for compatibility
with older bridges; a present non-boolean value rejects the response and, when `created` is true,
triggers a compensating delete. It is the bridge's policy: vibe-talk persists it and never accepts a
managed-mode writable choice from the UI. Managed message posts carry a path-safe `nonce` generated
once per logical post and kept unchanged across internal HTTP retries; bridges must pass that value
through as their provider request id. When the caller of the reply route sends an `idempotency_key`,
each part's nonce is derived from that key and the part's own text instead, so the caller's retry of
the same text reuses the same request id (`#195 send-resilience`); a `207` says whether its unsent
remainder keeps that property (`resumable`). Direct Discord posts do not carry this bridge-only field;
a keyed post to Discord itself carries Discord's own `nonce` (a 25-character fold of the part's key)
with `enforce_nonce`, which Discord honours for a few minutes (`#465 replication-c6-op-key-marker`;
see "The operation key on a post" below). The bridge must
implement idempotent `DELETE /channels/{id}`: deleting an already-absent registration still succeeds
with `204 No Content`. Opt in with `discord.channel_registration = true`. Settings then accepts a
channel link or provider reference, lets the bridge resolve it to the stable id used by vibe-talk,
checks that id is readable, and hides the writable checkbox. Only rows originally registered through
this managed flow are unregistered upstream on removal; direct and pre-migration rows remain local-only.
Direct Discord deployments keep the existing id, label, default-off explicit writable switch, and must
leave this setting off.

**The operation key on a post** (`#465 replication-c6-op-key-marker`). A post sent with an
`idempotency_key` hands each part's key to the provider's own invisible carrier, where it has one, and every read hands back a
key it finds there as the message's `op_key`, so nothing above the provider asks which one it is:

| Provider | Carrier | A repeat of the key | Reads return it |
|---|---|---|---|
| Slack | message `metadata`, `event_type` `vibe_talk_op_key`, `event_payload.op_key`; reads ask for it with `include_all_metadata` | posts again | from Slack's own Web API, once it has handed one back; through a bridge, never promised (it may echo only the keys of posts it saw succeed) |
| A registration bridge (Google Chat) | the `nonce`, the provider request id | answered with the first post | no |
| Discord itself | `nonce` and `enforce_nonce` | answered with the first post, for about two minutes | no |
| Anything else | none | posts again | no |

A transport in front of Slack that drops `metadata` posts the message without it, and reads then find
no key; nothing is invented. Where reads are not promised to return every key (a bridge in front of
Slack, which may only echo the keys of posts it saw succeed), a read without a key proves nothing: a
send whose answer was lost is matched by its words instead, and a key once seen is never cleared
because a later copy lacks it. Metadata filed under any other `event_type` is never read as a key.

**A post whose answer was lost is looked for before it is called uncertain** (`#465
replication-c6-op-key-marker`). When a part's answer may have been lost after the provider took it
(a timeout, a gateway's 5xx), the server reads the newest page of the part's destination, the
thread it went into or the channel itself, once, before it answers. It takes the message carrying
the part's key where a read returned one. Otherwise, only where the channel's provider names this
server's own account, it takes the one message by that account, created no earlier than the request
(`UNCERTAIN_PART_SKEW_MS`, two seconds of clock difference), that the server has not already seen
land as one of its own posts, with the part's words and no other key. Found, the part landed and
the send is answered as posted, so Retry cannot post it twice; not found, or where the read fails,
it stays uncertain as before. Where reads return every key and the part carried one, a message
without it is not taken. Not looked for: a reply on a provider that puts it in the answered
message's thread (Slack), whose thread is not known there; and any post to a provider that
itself recognises a repeat of a key (a registration bridge, or Discord within its window), where a
keyed post is safe to send again. The cache keeps a message's key with it, and a later copy without one
never takes it away.

A registration-capable bridge may also list the channels its account can see, which lets
Settings offer **Browse channels** (`#19 channel-browser`): a searchable list with one-tap Add and
the channels already tracked marked as such. The bridge implements `GET /channel-directory` with
optional `query` (trimmed, at most 100 characters; blank lists everything; matched in any case), `limit` (1 to 50, default
25) and `cursor` (the opaque `next_cursor` of the previous page of the same query). It answers
`{"entries":[{"source":"...","name":"...","registered_channel_id":"id-or-null"}],"next_cursor":"...-or-null","truncated":false}`,
in its own order and never more entries than `limit`. `source` is handed back unchanged as the
`source` of `POST /channels`; `registered_channel_id` names the bridge's existing registration, if
any; `truncated` says the bridge stopped listing before the end of what its account can see. A
malformed answer is refused rather than repaired. `401`/`403` reach the page as a refusal, and
`404`/`405`/`501` as "this bridge has no directory". vibe-talk probes nothing at startup: it offers
the list whenever `discord.channel_registration` is on, and a bridge without the route simply
answers the first read pending (below) and the poll with one of those statuses. Every string the bridge returns is drawn as text.
A leading `#` in a search is optional (`#371 channel-search-hash`): `#team` searches for `team`, at
every service, so the bridge is never sent it, and Slack, which writes every channel `#name`, finds
`#team-builds` for `team`, `Team` or `#team` alike. A search of nothing but `#` lists everything.
No directory read waits on a service (`#3201 vibe-talk-directory-pending-first`).
Each service's listing is kept on the server, per service, fresh for two minutes and
dated (`as_of_ms`) at any age past that until evicted: Slack's pages are walked and
named — DM and group names included — only behind an answer, and a bridge's answer to
the same search, cursor and page size is given again. A page not kept yet answers the
held prefix at once with `pending: true` (also `partial`, no `next_cursor`, not
`truncated`); the caller repolls the identical request — the page does, every second
for up to ten minutes, then offers Try again — while the walk lands behind it. A behind
failure is stored by page and surfaces, once, only to a poll that page is missing from,
so a denied or missing directory answers pending first and its real status next, and a
stale listing a refresh cannot replace keeps answering dated. `partial` without
`pending` still means follow `next_cursor` for the rest of a kept walk. Every change to
the list of channels here (an addition, a removal, a channel hidden or shown again)
forgets what was kept, and whether an entry is already on the list is always decided
afresh from the list. A service keeps at most 256 pages, the oldest going first. A caller
that ignores `pending` sees an empty or partial page instead of waiting.

A compatible provider bridge may separately implement `POST /channels/{id}/read` and opt in with
`discord.upstream_read_marks = true`. The web app then offers **Mark read in** *the service* under each
message's **⋯** menu, labelled with the scope it moves (the whole space). That action advances the provider's monotone cursor through the selected message; it does
not write vibe-talk's local read mark and does not archive the message. Thread-level behavior is
defined by the provider. A reply sent from vibe-talk moves it the same way, through the message the
reply answers or the root of the thread it starts, after marking that message Done (`#300
reply-marks-read`): see "A reply marks read what it answers" above. A reply's mark is made only on a
whole registration, because nobody pressed anything for it and the cursor covers the whole space.
Before the first one in a channel, once per run, vibe-talk reads the newest page of the bridge's main
timeline (`view=main&limit=1`, read reason `reply-mark`): a registration narrowed to one conversation
names it as `thread` there and is never marked by a reply, nor is a channel on a bridge without the
timeline contract (`thread_api` other than `"bridge"`), which cannot say. A `409` with
`"code":"thread_channel"` from this route, whoever asked the mark, is remembered the same way. The
bridge may return JSON or an empty successful response such as `204 No Content`. Direct Discord
deployments must leave the setting off.

**Clearing unread automatically, per channel** (`#232 upstream-mark-read`). vibe-talk reads only
some of the owner's channels, and those are mostly coding agents posting updates; in the service's
own client those updates bury the messages from people. With the same bridge opt-in, Settings offers
**Clear unread in** *the service* for each channel whose provider can do it: off (the default), a
dry run, or on. On, the SERVER moves the service's own read marker for that channel forward to the
newest message it has seen there (live, at startup, and when the owner presses **Mark read now**), so
that client's unread list keeps the people and vibe-talk keeps the agents.
vibe-talk's own read marks and Done state are not touched, and nothing is ever read back.

**Thread replies stay unread in Google Chat; only the main conversation is cleared.** Settings says
this in those words beside the switch. Google Chat keeps a separate read state for each thread, and
no supported interface available to the bridge can write it: the public REST and gRPC APIs, and the
command-line client the bridge drives, move only the space's own marker (checked on 2026-10-12).
Moving that marker leaves the replies inside threads unread, and Google Chat's Home feed is mostly
followed threads, so much of what shows as unread there stays unread. Google's Developer Preview MCP
tools for Chat include one that marks a thread read; a bridge with access to it could clear thread
replies too. That is a possible future path, not something any bridge here does today.

* **The setting is the server's.** It is kept in the store (one row per channel set, `off` when there
  is none), because the server acts with no page open. Write scope to change it, read scope to see
  it, and no MCP tool. A server without a store cannot offer it.
* **Ingest never waits for it.** Every created message, polled or pushed by an adapter, is noted in
  memory as its channel's newest. One push per burst: after 5 seconds with nothing newer, or after
  30 seconds of steady traffic, and never sooner than 30 seconds after that channel's last push.
  Pushes run one at a time, in the background.
* **Never backwards.** A message at or before the newest one already covered is never pushed, and
  that floor survives a restart and the setting being turned off. At startup each enabled channel is
  checked against its newest message, so one that arrived while the server was down is still cleared.
* **Failures retry** after 30 seconds, doubling to 15 minutes, plus up to a tenth more per channel,
  and never sooner than a `429`'s `retry_after`. A newer message replaces one waiting to be retried.
  The status line in Settings shows the last push, a failure and its retry time, or why the channel
  cannot be cleared.
* **Mark read now** (`#253 upstream-clear-polish`). While a channel is on, Settings offers a one-shot
  **Mark read now** button, **Try it now** in a dry run. It pushes the channel's newest message at
  once, through the same loop, skipping the quiet period and the spacing between pushes but never a
  retry wait after a failure. The button is disabled until the server answers, and the status line
  shows progress and then what that press came to, said from the push that answered it and never
  from a later one: marked, already read there, what a dry run would mark, failed (and when it is
  tried again), nothing newer to mark, waiting to retry after an earlier failure, the setting changed
  while it was on its way, or still on its way. The server holds the request at most 45 seconds, so
  a common 60-second proxy timeout never cuts it off; still on its way by then, Settings asks again
  every 4 seconds for up to 30 seconds, says what it came to as soon as that is recorded, and
  otherwise says it has not been answered yet. A mode chosen meanwhile and not saved stays chosen,
  with Save offered: no read puts the saved mode back over it. It changes no setting, and a channel
  that is off refuses it, so a page still showing On after another device turned it off cannot turn
  it back on. Turning a channel on pushes nothing by itself: the next message that arrives is pushed,
  and with it everything before it.
* **All channels at once** (`#349 channel-settings-all`, `#1815 vibe-talk-settings-density-and-channel-header`).
  With two or more channels, Settings' channel picker offers **All channels** as its first choice,
  and the Channel Settings header defaults to it. Chosen, the box reads the setting of every channel
  whose provider can clear unread and shows the mode they share, or **Mixed** when they differ (a
  choice that cannot be saved), with a line saying how many are in each mode and how many channels'
  services cannot clear unread at all. **Save** puts the chosen mode on each of those channels, one
  write per channel through the same per-channel setting, and says how many it reached and which
  refused. Mark read now is a push for one channel, so it is not offered there; Rename, Hide and Remove
  name one channel and step aside too, while Add a channel and Browse channels stay. With several
  chat services (`#355 provider-grouped-channels`) it is the chosen service's channels only, named
  **All Slack channels** for example, offered on the same terms within that service, so a Save never
  reaches another service's channels.
* **Every attempt is logged on one line** beginning `upstream-clear:`, naming the mode, the channel,
  the message and its time, and the outcome (`advanced`, `already-read`, `dry-run`, `skipped`, or
  `failed`). A dry run decides everything and writes nothing, so an operator can check what would be
  marked before turning it on.
* **What it cannot do.** The provider's marker covers the whole channel, so people's messages there
  are marked read too, and Settings says so beside the switch. A provider whose threads have their
  own read state keeps replies inside threads unread, as Google Chat does (above). The first push
  also clears the backlog, and the warning in Settings says that too.
* **Undo.** Turning it off stops all further pushes at once, and so does `DELETE /api/v1/storage`,
  which turns every channel back to off in the running server as well as in the store. Settings shows where the provider's
  marker was before vibe-talk first moved it; moving it back is a manual act in the provider's own
  tools, not a button here, because it would also mark unread whatever the owner has read since.

The bridge implements `POST /channels/{id}/upstream-clear` with exactly
`{"message_id":"...","dry_run":true|false}`. It finds its provider's current cursor, moves it through
that message only if the cursor is behind (never in a dry run), and answers
`{"scope":"space","channel_id":"...","message_id":"...","target":"<instant>","previous":"<instant>|null","advanced":bool,"dry_run":bool}`.
`advanced` says whether the cursor moved, and in a dry run whether it would have. `dry_run` is
required and must echo the request: a bridge that answers a dry run as a real push (or the other way
round) is not asked again for that channel until the setting is saved, because it may already have
marked messages read. It should serve this without making the owner's own actions wait long. `404` means it no longer holds the
message, and vibe-talk waits for a newer one; `409` with `"code":"thread_channel"` means the channel
cannot be cleared at all (for example one thread of a larger space, where the provider's marker would
also clear messages vibe-talk never received), and vibe-talk stops until the setting is saved again;
`429` with `retry_after` in seconds is waited out; anything else is a failure and is retried. An older
bridge answers `405`, which Settings reports as a failure saying the bridge needs updating. Direct Discord is never offered it.

Reading the cursor can be the scarce part. Google Chat allows about two read-state reads per user per
minute, and a bridge that read the cursor fresh before every automatic write, for every channel,
would spend that quota on its own. On this route, for a real push, a bridge may instead keep the
cursor it last read or wrote for each space and read it fresh only when that is several minutes old
or the target is not after it. Two calls always read it fresh instead, because a cached cursor
would make them wrong:

* **The owner's own mark**, `POST /channels/{id}/read` (**Mark read in**). It is rare, and it can
  name any message, however old, so a stale cursor below that message would let it move the cursor
  back behind what the owner has read since. It reads fresh before writing and writes nothing when
  the cursor is already at or past the message. A reply's mark (`#300 reply-marks-read`) is this same
  call, and vibe-talk spends it sparingly: it asks for a reply's message only when that message is
  newer than every message it has already marked there, by a reply or by **Mark read in**, since its
  last restart.
* **A dry run.** It writes nothing and exists to show what a real push would do, so its `advanced`
  and `previous` must be the provider's own, not a remembered value.

What the cache gives up on the automatic path, precisely. Each write's own target becomes the cached
cursor, so nothing the bridge writes ever lands behind its own earlier writes. What it cannot see,
for as long as a cached cursor is trusted, is anyone else moving the cursor. If the owner reads in
the provider's own client past the message being pushed, which can only be messages newer than it
that vibe-talk has not pushed yet, the push moves the cursor back to its target, and those newer
messages show unread there again until the next push marks them, normally seconds later, when
vibe-talk ingests them. The same goes for a second bridge (or any other client) writing the cursor
of the same space for the same account: this bridge's cache does not see those writes, and can move
the cursor back behind them. So two bridges that cache must not clear the same spaces for the same
account. A spent quota is answered `429` with `retry_after` (and a `Retry-After` header), on this
route and on `POST /channels/{id}/read`, so the server's own backoff waits it out instead of
retrying at once.

### Where it lives

One SQLite file at `storage.path`, which **must be absolute**. A relative path resolves against
the working directory, which in a container is a directory in the *image* — a store like that
works perfectly until the next rebuild and is then gone, with no error anywhere. The server
refuses a relative path at startup rather than discovering this later.

Unset means **off**, and off is loud: the store is a `DisabledStore` that refuses every call and
names the setting to add, and the routes that need it answer `503 storage_not_configured`. It is
deliberately not a silent in-memory substitute, because state that quietly evaporates on restart
is worse than state that was never promised.

### What is kept, for how long

Retention is enforced **on every write**, not by a sweeper that might never run: at most
`max_conversations` conversations (least recently active dropped first), at most
`max_turns_per_conversation` turns in one of them (further turns are refused, not silently
dropped), at most `max_summaries` cached summaries (least recently written dropped first; thread
names are counted separately against the same number), no conversation older than `retain_days`
days since its last turn, and no cached summary, thread sentence or thread name older than
`summary_retain_days` days since it was last **used**: written, or served to a write-token request
more than a day after it was last kept alive. A read-token request keeps nothing alive, because
that would be a durable write reachable from the read token. The defaults are 50, 1000, 2000, 30,
and `summary_retain_days` defaults to whatever `retain_days` is — so a host that lowered
`retain_days` keeps summaries no longer than it did. **`summary_retain_days` should not exceed how
long the chat provider itself keeps messages**: the age limit is what finally removes a summary
whose message was deleted upstream.

**Taking a channel off the list deletes its summaries.** Hiding a configured channel or removing
an added one, in Settings, deletes that channel's cached summaries and thread sentences at once,
from the store and from the running server's memory; its thread names are kept, so the channel
comes back under the names you knew, and its sentences are asked for again.

**A record of a send keeps a little of what it answered.** Each message the voice agent posted is
kept in its conversation as a `sent` row (`#270 voice-transcript-markers`), and the row's detail
names who wrote the message it replied to, that message's first few words (at most 80 characters)
and the name of the thread it went to: text written by someone else, kept for as long as the
conversation is, and served to a page that asks for records (`records=1`). Forgetting that
conversation, forgetting them all, and the purge remove it with the rest of the conversation;
taking the channel off the list does not, because the row is part of your conversation, not of
the channel's cache. The server also holds the last 32 sends, with their words, in memory for 15
minutes so the page can draw and file them; forgetting the conversations and the purge empty that
too.

**A keyed send is remembered for a day** (`#471 replication-c5-post-keys`). Every post sent with an
`idempotency_key` that landed, wholly or in part, is filed under its key with the words it was sent
with and what it came to, at most 4,096 of them and none older than 24 hours, so a repeat after a
restart is answered with the first post rather than posted again. The purge erases them;
forgetting the conversations does not, because they are the send log, not a conversation.

Two tables are deliberately outside all of it: the "dealt with" marks, which an age bound would
put back into the to-do list purely because time passed, and the **channel aliases**, which an age
bound would rename back months later with nothing on screen saying why. Both are bounded by
something other than time — a count, and the channel allowlist.

Without the message cache, the age bound is the only thing that collects an **orphan**. An orphan
is a cached summary whose message was edited or deleted upstream: it is unreachable by key, it is
filed under the current policy version, and nothing announces that its message changed. The
startup sweep cannot help — it deletes by policy version, and an orphan is under the live one.
With the message cache on, the cache is where the server learns of an edit or a deletion, and a
summary of the old text is deleted once the change is written (see "The message cache"). A change
the cache never hears of is still left to the age bound.

**Deleted means overwritten.** The store sets SQLite's `secure_delete`, so from this version on a
purged or pruned row is zeroed in the file rather than left in a free page for anyone who reads it.
Free pages an older build left behind keep their old bytes until SQLite reuses them or the file is
vacuumed (`sqlite3 FILE 'VACUUM'` with the server stopped). All of this reaches only this file:
**copies of the store that something else made — a backup, or a deploy script that
copies the file before an upgrade — are not reached by the purge**, and have to be pruned where
they were made.

### How an operator purges it

Three ways, all of which erase everything — transcripts, read marks, "dealt with" marks,
cached summaries, channel aliases, the noise rules (back to the default), the voice send setting
(back to the configured default), the owner's instructions for the voice agent (back to the
shipped prompt), the tag on the voice agent's posts (back to the default), and every channel's
clear-unread setting (back to off, in the running server too) alike:

1. `DELETE /api/v1/storage` with the **write** token, on a running server. This is the only
   complete erase over HTTP: `DELETE /api/v1/conversations` clears transcripts and deliberately
   leaves the read marks alone, because the two are different records. It also empties three of
   the copies of channel text held in memory — read-aloud's recent messages, the voice catch-up's
   channel windows with their pushed changes, and the reads a bridge's `recent_view_shadow` holds
   waiting for their check — and a read already running keeps nothing of what it brings back. It
   erases the message cache file too, which is beside the store rather than in it (`#208
   persistent-cache`). It does **not** empty the other copies in memory, listed below;
2. delete the file (`rm ~/.local/share/vibe-talk/vibe-talk.sqlite3`) — with the server stopped; or
3. delete the mounted directory, which is also what `scripts/run.sh --status` prints.

**The purge erases the store, not everything in memory.** These copies of channel text outlive
`DELETE /api/v1/storage` until they age out, are evicted, or the server restarts:

* the live stream's replay tail: up to 200 published changes per channel, with their text, which a
  page that attaches after the purge is sent (see "The stream");
* read-aloud tickets: each holds one message's text as it will be spoken, at most 512 of them, for
  up to ten minutes;
* thread names and their one-sentence summaries already read from the summary cache: the purge
  erases the rows, but the server goes on answering from what it read before; and
* smaller records, such as the paren tags remembered for headings (`#242 rich-headers`).

So when nothing read from a channel may be left in memory either, restart the server after the
purge.

Unsetting `storage.path` is **not** one of them. It turns the feature off for the next run and
leaves every byte already written exactly where it is — which is the opposite of a purge, and is
worth saying because it looks like one.

### Security posture — this is new, and it is a change

This is the first thing vibe-talk retains at rest, and what it retains is your own speech
plus Discord text written by third parties.

* The database file is created `0600` and its directory `0700`.
* It is **not encrypted**. Anyone with filesystem access to the host — another process running as
  the same user, a backup, a stolen disk — can read every transcript. There is no key management
  here and pretending otherwise would be worse than saying so.
* The bind mount means state now **outlives the container, the image, and a token rotation**. A
  rebuild no longer clears it. That is the point, and it is also the risk.
* Message content still never reaches the access log at INFO; see below.
* Conversation ids are validated against `[A-Za-z0-9_-]{1,64}` before they are used as a key,
  because they arrive from the vendor and from the browser.

### Cached summaries

`src/summarize/` is a second trait over the same store. **Two** implementations ship: one plain
Messages API call per summary when `[summaries.llm]` is configured (see [Summaries](#summaries)),
and otherwise the conversational agent named in `[elevenlabs]`, asked in text. The server says what
is running at startup, and every summary answer carries the summariser's name, so a page can never
imply a model summary it did not get.

There used to be a second one, `extractive`, and it was the default: truncation, no model, no
network, no cost. It has been **deleted**. It never comprehended anything — what it returned was
the opening of the message it claimed to summarise, which is exactly what a collapsed row already
shows you — so it was an intermediate step, not a product.

`summaries.backend` and `VIBE_TALK_SUMMARY_BACKEND` no longer select anything, but both are still
READ, so that a configuration naming the removed summariser is answered rather than ignored.
`extractive` is refused at startup, by name, saying it was removed and what runs instead.
`elevenlabs_agent` — which one release ago was the documented way to ask for real summaries, and is
therefore sitting in live configuration files — still boots, with a loud warning that the key is
dead and should be deleted; refusing it would stop those servers for no behavioural gain, since it
names exactly what they now get anyway. Anything else is refused as unknown.

The consequence is worth stating plainly rather than leaving to be found: **without
`[summaries.llm]`, the ElevenLabs credentials are load-bearing for summaries.** Without either there
is no summariser at all. The
server still starts and says so; `/summary` then answers `503 summarizer_not_configured`, and
the app states the reason once above the list and marks the rows it asked about "summary failed".
It does not fall back to truncation, because a silent fallback is indistinguishable from the agent
answering badly. Regeneration also now costs vendor calls where it previously cost nothing.

Message summaries are also the owner's choice, and **off unless he turns them on**: "Summarize
collapsed messages" in Settings › Messages, a synced setting (`vibe-talk.voice.summarize-collapsed`,
`"1"` on) that the Summaries chip over the list also turns. With it off the app asks for nothing, and
`/summary` answers `409 summaries_off` before the message is fetched or the summariser asked, so a
client that does not read the setting costs no model call either. A server with no store has no
synced settings, and there the app alone decides. Thread cards are summarised by the thread namer
and do not read it. `#564 message-summary-toggle`.

What is actually load-bearing here is the **cache key**, because a cached derived value has one
failure mode and it is silent. What decides what a summary says is the prompt, whatever else the
backend contributes, every `[summaries]` setting that changes the wording, and the message text.
All but the last are folded into `summarize::policy_version` — one function, one string, part of
every key — so changing any of them makes every summary produced under the old policy unreachable
at once, and a startup sweep deletes the entries. The message text is a separate `content_hash`, so
an upstream **edit** invalidates one entry rather than the whole cache. Settings that change no
word of a summary — the threshold, the reply deadline, the length an answer is cut at — are kept out
of the key on purpose: see [Summaries are kept](#summaries-are-kept).

The backend's own contribution comes from the trait rather than from a constant beside the
constructor: `Summarizer::backend` gives the slug and `Summarizer::policy_input` gives everything
else. That matters for the agent backend, whose answers depend on *which agent* — a different
`elevenlabs.agent_id` is a different model, a different system prompt and a different voice of
writing, and it lives outside `[summaries]` entirely. It goes into `policy_input`, so repointing
the deployment cannot serve the old agent's summaries.

The version is deliberately legible (`v2-elevenlabs-agent-w3-c160-8f1b…`), because a stale entry is
diagnosed by someone with a shell. It is FNV-1a and is **not** a security hash: it detects a
configuration change, and nothing more.

Deleting the extractive summariser moved that string three ways at once — the slug, the policy
input, and the removal of the old `backend` term from the hash — so **the first start after this
change empties the summaries table**. That is the sweep working, not a bug: re-serving an
extractive prefix under an agent key is precisely the silent stale summary the version exists to
prevent. The number swept is logged at INFO at startup and nothing else announces it.

A summariser is a model being fed channel text, so the request goes through `src/untrusted.rs`
exactly as the MCP path does — the instruction outside the fence, the message inside it. That is
structural rather than a convention: `SummaryRequest` holds the built prompt in a private field
and the only constructor builds it through `untrusted::fenced`, so a backend cannot be handed
channel text that was never framed, and a test reads back what the summariser was actually given
rather than rebuilding it. The fence is not decoration here: the summariser really is a model
reading other people's text, so the instruction it is given and the surrounding messages it is
given are two different kinds of input and are framed as two different kinds of input. Being short
is not an exemption.

A cached summary is a second at-rest copy of other people's text under the same file, with the
same `0600`. It is bounded by retention, it goes with the rest on a purge and with its channel when
the channel is taken off the list, and it is never written by a read-scope caller: `/summary` answers a read token and serves it from the
cache, but only a write-scope caller's answer is filed. The read token is the one pasted into the
voice agent, and a durable write reachable from it is what the two-token split exists to prevent.

### Summaries from the ElevenLabs agent

> **Nothing in this section has been run against live ElevenLabs**, and this section is now the
> whole of message summarisation — there is no second summariser and no setting that selects one.
> The protocol was read out of the vendor's SDK. Every offline test drives the real socket client
> against this repository's own mock, which was written from the same reading — so the two agree
> with each other, not with the vendor. The first real conversation is the experiment, and it is
> instrumented to be one.

There is no REST endpoint for "send this text to my agent, get text back". `simulate_conversation`
looks like the missing one and is not: it is deprecated, and what it simulates is the *user*. The
only path is the conversation WebSocket the browser uses, so `src/elevenlabs/socket.rs` opens one,
sends `conversation_initiation_client_data` with `conversation_config_override.text_only = true`
— which suppresses speech synthesis, the expensive half — asks a `user_message`, and reads until
`agent_response`. It answers the vendor's application-level `ping` events while it waits, because
a conversation that stops echoing them is closed for being idle.

**The pool is the design.** A ConvAI socket is a *conversation*: everything sent down one stays in
the agent's context, including the agent's own previous answers, and there is no event that resets
it. Summarising twenty messages down one socket makes each summary an input to the next — context
grows without bound, cost grows with it, and later summaries are written in front of earlier
people's messages. A socket per summary avoids all of that and pays a mint, a TLS handshake, a
WebSocket upgrade and an initiation round trip every single time, on a vendor that bills
connection time as well as tokens.

So there is **one pooled conversation, recycled every `summaries.max_per_socket` summaries
(default 8) and closed after `summaries.socket_idle_seconds` of quiet (default 30)**. Counting in
prompt-equivalents, the k-th summary on a shared socket carries about *k* of them, so a socket
serving *N* costs about *N(N+1)/2* where *N* separate sockets cost *N*: at N=8 that is 36 for 8,
with the handshake paid once instead of eight times; at N=32 it would be 528 for 32 and the
quadratic term has overtaken the handshake it was meant to amortise. Both numbers are folded into
the cache key, because both change what a summary says. A pooled conversation that fails on its
first write is retried **once** on a fresh socket — a vendor is free to close an idle conversation
from its end, and failing a summary for that would make the pool a source of errors the naive
design does not have. A *fresh* socket that fails is a real failure and is not retried.

**Plain text.** The summary is rendered with `textContent` and read aloud, so a markdown bullet is
an asterisk on the screen and a word in the ear. The agent is told so, in `PLAIN_TEXT_RULE`, which
is part of the cache key; and because an instruction is a request a model may decline, what comes
back is flattened — leading heading and list markers, paired `**`/`__`, and everything
`summary::condense` already removes. Deliberately conservative: a single `*` is left alone,
because mangling "the `*` operator" is worse than the bullet that was already stripped.

**It measures itself.** How a round trip to a hosted conversational agent compares with a
full-size model is an open question nobody here has a number for, so the first real run answers it
rather than needing a separate experiment. Every summary answer carries `generated_in_ms`
(`null` for a cache hit or a message below the threshold — a zero would claim the vendor answered
instantly), `ops` logs one INFO line per request with the backend and the elapsed time, and the
agent backend logs its own breakdown: `connect_ms` (what the pool exists to avoid paying),
`answer_ms`, `reused_socket` and `socket_turn`.

The four failures stay apart, as everywhere else on the ElevenLabs side: not configured (names the
setting, dials nothing), refused (the vendor said no — a rejected key at the mint, or a close
frame on the socket), unreachable, and a shape this server cannot read. `summarizer_refused` is
its own code precisely because "the key is wrong" and "the network is down" are fixed differently.
Every error built from a vendor response goes through `redact`, against both the account key **and
the minted URL**, which carries a single-use token and is quoted verbatim by a connect failure.

### Migrations

`src/store/sqlite.rs` holds an append-only `MIGRATIONS` list and records progress in SQLite's
`user_version`. Opening an older file applies the missing steps. Opening a file written by a
*newer* vibe-talk is **refused**, naming the reason — a downgrade that wrote through the old
statements would corrupt data quietly.

**Rolling back past a step.** Because a newer file is refused, going back to an older build means
taking the file back too. **Take a copy of `storage.path` before an upgrade.** Restoring that copy
is the simplest way back to an older build. The other way is to undo the newest steps by hand, with
the server stopped, newest first; each step's note below says how.

**Step 25 (`discuss-transcript-persist`)** only adds the `discuss_records` table, one JSON
row per channel/thread holding the saved Discuss record, so with the server stopped it can
be undone in place; reopening Discuss then asks the model afresh:

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE discuss_records; PRAGMA user_version = 24;'
```

Run that only on a file at version 25, and only when the build being returned to predates the step.

**Step 24 (`#934 voice-page-reply-parent-arrow`)** only adds the `reply_pointers` table, which
message each reply this server posted answers, so with the server stopped it can be undone in place;
replies read from a provider that keeps no pointer of its own (Slack) then lose their arrows to
their parents, unless the provider returns the message metadata that names them:

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE reply_pointers; PRAGMA user_version = 23;'
```

Run that only on a file at version 24, and only when the build being returned to predates the step.

**Step 23 (`#602 history-settings-and-limits`)** only adds the `history_modes` table, each
channel's own history mode chosen in Settings › Channels, so with the server stopped it can be
undone in place, every channel then following `[message_cache] backfill` again:

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE history_modes; PRAGMA user_version = 22;'
```

Run that only on a file at version 23, and only when the build being returned to predates the step.

**Step 22 (`#549 own-read-stored`)** adds the `own_decided` table, which of the owner's own
messages have had their first read state decided, and the `dismissals.own` column, which says a
Done mark was written by "Mark my own messages as read" rather than by the reader, so the two are
bounded apart. With the server stopped it can be undone in place; every Done mark stays, the
owner's first marks then sharing the reader's bound as before the step:

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE own_decided; ALTER TABLE dismissals DROP COLUMN own; PRAGMA user_version = 21;'
```

Run that only on a file at version 22, only with an `sqlite3` new enough for `DROP COLUMN` (3.35 or
later), and only when the build being returned to predates the step.

**Step 21 (`#471 replication-c5-post-keys`)** only adds the `post_keys` table, the send log's
settled posts, so with the server stopped it can be undone in place, losing nothing but that memory
(a repeat after the next restart is posted again unless the provider recognises its key):

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE post_keys; PRAGMA user_version = 20;'
```

Run that only on a file at version 21, and only when the build being returned to predates the step.

**Step 20 (`#458 replication-c9-lattice-fixes`)** only adds two tables: `thread_hue_tombstones`, the
colours the per-channel bound evicted, so a thread read again gets its colour back, and
`read_mark_epochs`, which lets a forgotten read mark refuse a stale mark sent after the forget. With
the server stopped it can be undone in place, losing nothing but those memories (an evicted thread
may be coloured afresh, and a stale mark is applied again, as before the step):

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE thread_hue_tombstones; DROP TABLE read_mark_epochs; PRAGMA user_version = 19;'
```

Run that only on a file at version 20, and only when the build being returned to predates the step.

**Step 19 (`#457 settings-server-side`)** only adds the `client_settings` table — the owner's
synced settings (every Settings section but Screen and keys), one row per choice actually made,
with when this server took it — so with the server stopped it can be undone in place, losing
nothing but those choices (an older build keeps them on each device again, where each browser
still holds its own copy):

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE client_settings; PRAGMA user_version = 18;'
```

Run that only on a file at version 19 (`PRAGMA user_version;` says), and only when the build being
returned to predates the step.

**Step 18 (`#427 server-thread-hues`)** only adds the `thread_hues` table — the colour this server
assigned each thread, when its root was posted, and the order the colours were handed out — so with
the server stopped it can be undone in place, losing nothing but the assignments (an older build
colours threads in the browser again, and this build re-opened on the file would colour them afresh):

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE thread_hues; PRAGMA user_version = 17;'
```

Run that only on a file at version 18 (`PRAGMA user_version;` says), and only when the build being
returned to predates the step.

**Step 17 (`#270 voice-transcript-markers`)** added one nullable column, `turns.detail`, which holds
what a transcript row records beyond words. It also brought two kinds of row: `sent`, a message the
voice agent posted, and `marker`, which records a conversation's start or a draft that was not
sent. A page that does not ask for records never sees either. To take a file back to step 16,
stop the server and run this, with the path to your file:

```sh
sqlite3 -bail /path/to/vibe-talk.sqlite3 <<'SQL'
.bail on
BEGIN IMMEDIATE;
ALTER TABLE turns DROP COLUMN detail;
DELETE FROM turns WHERE speaker IN ('sent', 'marker');
DELETE FROM conversations WHERE id NOT IN (SELECT DISTINCT conversation_id FROM turns);
PRAGMA user_version = 16;
COMMIT;
SQL
```

**It needs `sqlite3` 3.37 or later** (`sqlite3 --version`): every table in the file is `STRICT`,
which an older tool cannot read at all, and `DROP COLUMN` itself needs 3.35. The script is written
so that an older one changes nothing. Without `-bail` and `.bail on`, the command-line tool reports
each statement it cannot run and carries on with the next, so an older `sqlite3` still stamped
version 16 and committed, with `turns.detail` still in place: a file the old build opens, but one
this build then refuses to open, because the column its upgrade adds is already there. With both,
the tool stops at the first refusal and the open transaction is rolled back; and the `DROP COLUMN`
comes first, so that refusal comes before any change. It exits non-zero either way, so a script
that runs it can tell. (Checked on `sqlite3` 3.34.1: it stops at the `DROP COLUMN` and the file is
byte-for-byte unchanged.)

No conversation's preview needs repair, because a record row never sets one. A spoken yes that
was tagged as the answer to a send stays an ordinary `you` turn.

**Step 16 (`#303 voice-post-prefix`)** only adds the one-row `voice_post_prefix` table, so with the
server stopped it can be undone in place, losing nothing but the owner's saved tag:

```sh
sqlite3 /path/to/vibe-talk.sqlite3 'DROP TABLE voice_post_prefix; PRAGMA user_version = 15;'
```

Run that only on a file at version 16 (`PRAGMA user_version;` says), and only when the build being
returned to predates the step; a later step must be undone first, and its own note says how.

## The message cache

**The problem.** Every page load, every catch-up of the voice agent and every digest reads the chat
provider afresh, and a provider can be slow: a rate limit, or a bridge's own fetch, puts seconds
between a question and its answer. A copy of recent messages on the server's own disk is what
later work answers from: a page drawn while the provider is down, and counts and search over
history the provider will not walk quickly.

**What this build does.** `#208 persistent-cache`, milestones `cache-fill` and `cache-serve`
(`#384 cache-serve`). Once an operator turns it on, the server keeps a copy of the messages its
own reads see, in a SQLite file of its own. It applies the deletions and edits it learns of, and
erases what it may no longer hold. By default **nothing is answered from it**: every route and
every tool reads the provider exactly as before, and for each read the cache could answer the
server counts what it would have answered and whether that would have matched the provider, so
serving can be judged from numbers first. With `serve = true` in the table as well, two reads
are answered from the cache at once (see "What answering from it does" below), each still
checked against the provider by a read behind it.

**Off unless an operator turns it on.** With no `[message_cache]` table, no cache file is opened
and the server behaves as it did before the cache existed. With `enabled = false`, no cache file is
opened either, but the server knows of the cache: at startup it erases every cache file it made,
Settings shows the group with its switch off, and diagnostics and the hourly log line report it.

**What it depends on.**

* A store (`storage.path`). The cache's off switch, and the list of cache files this server has
  made, are kept beside the store.
* A Unix host, and a directory only this account can enter.
* The bundled SQLite. The cache needs FTS5, its trigram tokenizer and `secure-delete`. It checks
  for them when it opens, and if one is missing the server runs without a cache.

### What it holds, and where

* **One SQLite file, separate from the store.** The cache is never tables inside the store, and
  is never attached to it. It holds message rows (text, author, times, thread membership) for the
  channels on the server's list only, with:
  * a full-text index of their text;
  * the stretches of each channel's history known to be complete ("coverage");
  * a tombstone for each message deleted upstream, holding only ids and times and kept seven
    days, so that a read which began before the deletion cannot bring the message back;
  * per channel, when a change for it was last left out, so that a restart does not trust what it
    left in doubt (see "Deletions and edits").

  No summary is ever in it: summaries stay in the store.
* **Where.** `[message_cache] path`, which must be absolute and must not be the store's own file.
  By default the file is beside the store, named after the store and this host:
  `<store stem>.message-cache-<host>.sqlite3`. So a store at
  `/var/lib/vibe-talk/vibe-talk.sqlite3` on a host called `reader` gets
  `/var/lib/vibe-talk/vibe-talk.message-cache-reader.sqlite3`. The host name only guards against
  collisions. A copy synced to another machine is not that machine's cache, and that machine's off
  switch never finds it. SQLite's `-wal` and `-shm` files sit beside the cache file, and so does
  `<path>.lock`.
* **Private.** The file is created `0600` before SQLite opens it, so its working files are `0600`
  too. Its directory must belong to this account and have no group or other permission bit.
  * A directory the server creates is made `0700`.
  * An existing directory with looser permissions is refused, never changed. The cache does not
    open, and its status says `filesystem`.

  With the default path, that directory is the store's own.
* **One process.** The server holds an exclusive `flock` on `<path>.lock` for as long as it runs.
  A second server configured with the same path refuses to open it (`locked`), so two servers can
  never erase each other's file.
* **The sidecar.** `<storage path>.message-cache.json` sits beside the store. It is `0600` and
  written atomically. It holds:
  * the owner's off switch, and when it was turned off;
  * every cache path this store's server has ever opened;
  * since when the configuration has had no `[message_cache]` table.

  It is deliberately not in the store. Purging the store cannot turn the cache back on, and
  restoring an older copy of the store cannot lose the switch. A sidecar that cannot be parsed is
  read as **off**, because the safe reading of a damaged switch is the one that erases. Leave it
  alone.
* **Bounded on write.**
  * **Age.** Nothing older than `max_days` is written, counted by the message's own time. An
    hourly pass deletes what has aged out since, and any message not re-checked against the
    provider for seven days.
  * **Size.** `max_megabytes` bounds the file, its `-wal` and its `-shm` together. Past it, the
    oldest messages across all channels are deleted until the total is under 90 % of the bound.
  * **One channel.** A conversation the provider itself keeps for less time can have its own
    limit, set with a `[[message_cache.channel]]` entry.

  Neither bound is measured yet against real messages. At about 2.4 KB a message with its index
  (an estimate), 256 MB holds on the order of 70,000 to 100,000 messages.

It is **not encrypted**. Anyone who can read this account's files can read it, as with the store.

### Turning it on for a host

**Enabling it fills the file and measures what it would have served.** Answering from it is the
separate `serve = true`, off by default: turn it on only once the shadow counts for the host's
providers show serves agreeing with the provider, with no `extra_rows`. #297
cache-coverage-races closed the races found so far that would have let it claim more than it
holds; the ones a serving build had still to settle, and how this one settles or refuses them,
are in this section below and in detail in the design note for `#384 cache-serve`.

1. **Deploy this build first, without the table, and let it run.** A build from before
   `summary-keep` refuses to start with a `[message_cache]` table at all (an unknown section). The
   lines must never reach a host before a build that reads them.
2. **Choose a directory outside anything that is synced or backed up**, and run the canary
   preflight below against it. The cache holds other people's messages. Once a sync or backup
   agent has taken a copy, turning the cache off never reaches it.
3. **Add the table to that host's overlay** (see
   [One config file, two hosts](#one-config-file-two-hosts)), with three keys:

   ```toml
   [message_cache]
   enabled = true
   max_days = 14
   path = "/srv/vibe-talk-cache/vibe-talk.message-cache-web1.sqlite3"
   ```

   Name the file the way a cache file is named, `<name>.message-cache-<host>.sqlite3` (here for a
   host called `web1`), so that the canary below is named like it.

   `max_days = 14`, rather than the default 90, keeps less while it is unknown how long the
   provider keeps each conversation. A conversation kept upstream for a day gets its own entry:
   `[[message_cache.channel]]` with `id` and `max_days = 1`.

   **Then choose how much history the server gathers** (`#595 cache-full-history`, see [The
   backfill](#the-backfill)): leave `backfill` out for the recent days alone, or gather every
   channel's whole history so that the server's search becomes complete:

   ```toml
   [message_cache]
   enabled = true
   backfill = "full"          # no max_days: every day is kept
   max_megabytes = 2048       # about 4.1 KB a message (cache schema 5), with room to spare
   path = "/srv/vibe-talk-cache/vibe-talk.message-cache-web1.sqlite3"
   ```

   A channel can differ from that in Settings › Channels (`#602 history-settings-and-limits`). On
   btrfs, set compression on the cache's directory before the first start; the mount option alone
   does not compress a SQLite file (see "Filesystem compression" under [The
   backfill](#the-backfill)).

   `vibe-talk cache-stats PATH` measures what a cache file holds, read-only and beside a running
   server: its bytes on disk, per table and index and per message, and for each channel its
   messages, replies, threads, text bytes, the span of days held and where its full walk stands.
   It prints channel ids and numbers, never message text, and needs no `sqlite3` on the host
   (whose own may be too old for the file's `STRICT` tables).
4. **Restart, and read the startup line:** `the message cache is open; it is filled from what
   write-scope and server-owned reads see`, with the path, `max_days`, `max_megabytes` and
   `serve` (whether reads are answered from it: `false` unless the table says `serve = true`).
   A cache that cannot open leaves the server running without one.
   The log says why, and so does the status, as a code (see "Diagnostics and logs" below).

Every key, with its default and range, is in the "Message cache" row of the table under
"Configuration" above.

### Before the first enable: the canary preflight

A file-sync or backup agent may take a directory by rules that cannot be seen from the host. A
check made after the first cache file exists comes too late by construction: the copy is already
taken. So, before the first enable:

1. Create an empty file named the way a cache file is named, `canary.message-cache-<host>.sqlite3`,
   in the directory the cache will use. Do not put it at the cache's own path. `<host>` is what
   `uname -n` prints, which may be the fully qualified name. A cache `path` named some other way
   needs a canary named the way that file is, with its first part changed.
2. Wait for at least two of the agent's cycles.
3. Look in the agent's own record of what it has taken (its manifest, index or listing), and
   confirm the canary's path is not there.
4. Remove the canary.

If the path is there, choose another directory. If the host has a deploy script, repeat the check
from it on every deploy: an agent's rules can change. The server cannot run this check itself,
because it cannot know which agents run on its host.

### Turning it off, and rolling back

* **Turning it off for a host.** Set `enabled = false` in the overlay and restart. At startup the
  server erases every cache file this store's server ever made, and logs the bytes removed. That
  means each path the sidecar lists, and each file in the store's directory that is named like one
  of this store's default cache files (`<store name>.message-cache-<host>.sqlite3`, for any host)
  and whose header says it is one. A file the server did not make is left alone, and so is another
  store's cache in the same directory, which belongs to another server.
* **Removing the table is not the same.** With no `[message_cache]` table, nothing is opened, but
  nothing is erased at first either. At every start the server warns that a message cache of that
  many bytes, left from an earlier configuration, is present and unused. It erases the cache once
  the table has been absent for seven days in a row, so that an overlay missing for a day does not
  throw away a copy that took days to fill.
* **Rolling back.** No build before this one ever erases a cache file:
  * a build from `summary-keep` on, but older than this one, starts with the table and leaves the
    file where it is. Its startup line says
    `[message_cache] is present; this build has no message cache`, or
    `[message_cache] is read and valid; this build does not open a message cache`;
  * a build from before `summary-keep` refuses the table and does not start.

  So, before rolling back past this build, **set `enabled = false` and deploy, or turn the cache
  off in Settings**. Either one erases the file while a build that can still erase it is running.
  Then keep `enabled = false`, which every build from `summary-keep` on accepts, or **remove the
  overlay lines**. Remove them before rolling back past `summary-keep`. Removing the lines alone
  only starts this build's seven-day count: an older build never finishes it, and the file stays
  on disk with nothing left to manage it.
* **By hand**, with the server stopped: delete the cache file and its `-wal`, `-shm`, `-journal`
  and `.lock` files. While the configuration still enables the cache, the next start opens a
  fresh, empty file.

### The owner's switch

The switch is in Settings, under **Storage and connection**, in the group "Saved messages on this
server". The group is shown only to the write token, and only when the configuration has a
`[message_cache]` table. It shows what the cache holds (its size, messages, channels, the oldest
time covered, and the limits), a switch, and Erase. Turning the switch off, and Erase, each ask
first.

* **Off** (`PUT /api/v1/message-cache` with `{"enabled": false}`) writes the off switch into the
  sidecar **first**, and erases second.
  * If the switch cannot be saved, nothing is erased, and the route answers
    `500 message_cache_switch_unsaved`.
  * A crash between the two steps erases at the next start.
  * Every cache file this server made is erased, not only the open one.

  **Off outlasts a restart, and it outranks the configuration.** While the sidecar says off,
  `enabled = true` opens nothing and erases at every start. Only the owner's on clears it.
* **On** (`{"enabled": true}`) clears the switch and opens a fresh, empty file. It is refused with
  `409 message_cache_not_enabled` while the configuration does not say `enabled = true`. In that
  direction, the operator's configuration outranks the owner's switch.
* **Erase** (`DELETE /api/v1/message-cache`) erases the open file and opens a fresh, empty one in
  its place, so the cache stays on. With the cache off it erases nothing.

All three need the write scope, and no MCP tool reaches them. Each answers the status (see below),
or `409 message_cache_not_configured` when there is no table. After any erase of the whole file,
each provider's account is checked again before anything more is filled.

**The storage purge** (`DELETE /api/v1/storage`, see "How an operator purges it") erases the cache
as Erase does, along with every other cache file this server made. It leaves the switch exactly as
it was: a purge never turns the cache on, and never turns it off. Its `purged` list names
`message_cache`.

### What erases what

| When | What is erased |
|---|---|
| The owner turns the cache off; the configuration says `enabled = false`; the sidecar says off at startup; the table has been absent for seven days | Every cache file this server made |
| Erase in Settings (`DELETE /api/v1/message-cache`); the storage purge | The open file, replaced by a fresh one while the cache is on. The purge also erases every other cache file this server made |
| A channel taken off the list: removed in Settings (`#3418 hide-channel`: hiding one from the picker erases nothing), or deleted from the configuration | That channel's messages, and the store's summaries of it |
| At every start, and whenever the list changes: anything not on the list (a channel no longer listed, a hidden one, one under a provider key that no longer exists) | Those channels' messages, and the store's summaries of every channel no longer listed under any provider |
| A provider refuses a read of a channel or a thread (a 403 or 404; from Slack, only `channel_not_found`, `not_in_channel` or `thread_not_found`, never a 403 or 404 that carries no Slack code, which something in front of Slack answered; from a Discord-protocol provider, only one whose body is its own JSON error, never an HTML page or a line of text, which something in front of it answered), and the server's own read, ten minutes later, is refused the same way | That channel and the store's summaries of it; or that thread's messages and the store's summaries of them |
| A provider refuses the credential for 24 hours, or Slack answers `account_inactive` or `token_revoked`; a provider's account is no longer the one the file's messages were read as | Everything held from that provider |
| A file from an incompatible schema, or a file of ours that SQLite cannot read | The file, rebuilt empty |

**The startup sweep waits for the store.** The list at startup includes the channels added in the
app and the configured channels hidden, and both come from the store. A store that failed to
answer would leave the list short, and sweeping to a short list would erase every channel added in
the app. So nothing is swept, and nothing filled, until the store has answered both. If it never
does, the only change to the file for the life of the process is a deletion the live feed pushes,
which still takes its message out.

**Deletions and edits.** The server learns that a message was deleted upstream from a pushed
deletion, from a delta that reports it, or from the message's absence from a listing that proves
complete the stretch it was in. It then deletes the message from the file and leaves a tombstone.
Only a read that began after the deletion brings the message back; a pushed change never does.
That holds for a message the file never held as well: a read that began before a later listing
proved a stretch without the message, and lands after it, leaves a tombstone where the message
would have gone. The last two minutes before a view's newest message are the exception, because a
provider may list a message there late: a listing proves nothing about them, so a message missing
from one there, or brought back by an earlier read landing late, is kept until a later listing
settles that stretch. It is never counted as one the cache would serve unless the latest read of
the view's newest end listed it, and those two minutes count only as far down as that read
listed: a message seen since by anything else (a push, a post, a read by id) says it exists, not
that nothing beside it is missing, and one written above the newest message that read listed (a
post of the server's own, say) is never counted at all. An edit replaces the text, unless what the cache holds was seen later. A message
the live poller publishes counts as seen when the poller's read began, not when it published it.
In both cases a summary of the old text is deleted from the store once the change is written.
Turning the cache off never deletes a summary. A message the server does not re-check is deleted
within seven days anyway, and the cache's record that the stretch it was in is held whole goes in
the same pass, so nothing would ever be answered for that stretch without it.

A deletion is applied whatever is known of the provider's account: while it is being checked,
while its credential is refused, and before the startup sweep. It writes nothing an account could
have read, and an account found later to differ erases the provider anyway. Anything else seen in
that time, an edit included, is left out, and the channel is marked suspect. That is written to the
file, a time and nothing more, so the next start remembers it. From then on, no message of the
channel seen before is trusted until a read that began afterwards has seen it again, and no view's
newest messages until a read of that view's newest end that began afterwards has landed. A read
lifts the doubt about what it saw and nothing else: a thread's page says nothing about the
channel's other messages, and a page of the newest two says nothing about the messages below them.
The same holds for a change the server could not keep up with (its queue to the file was full) and
for one whose write to the file failed (a full disk, an I/O error, another program holding the
file): either marks the channel suspect at once, and the file records it as soon as it takes
writes again, at the latest as the server stops. A record the file still cannot take then is lost
with the process.

An erase the file refuses the same way is not given up: what it covers is not read from the cache,
and the server tries the erase again, a second or more apart, until the file takes it. A channel
taken off the list is erased then even if it was put back in the meantime: changes on their way to
the file for it when it was taken off were set aside, and what the file holds of it can no longer be
trusted. That is in memory only: a server stopped before then, with the file still refusing, starts
again with the rows it could not erase. A channel still off the list is swept at that start; one put
back keeps its rows, and one whose access was lost keeps them until the refusal that asked for the
erase is heard again. Either way nothing the live feed told the server before that start is taken as
proof that a held message is current.

An erase of a whole channel, however it comes (its access lost, its provider erased, or the channel
taken off the list and put back), takes with the channel's messages the tombstones of the deletions
the live feed had reported, and the edits it had reported. A read that began after the erase may
still bring a copy older than one of them: a bridge's copy it could not bring up to date is dated
when the bridge last saw the channel. Nothing would then hold the deleted message, or the old text,
back. So once the erase is carried out the channel is in doubt too, as after a change left out: no
message of it seen by then is trusted until a read that began afterwards has seen it again.

The same holds wherever the live feed reported a change the file never took. A channel off the list
takes none: the server offers nothing for it, and refuses an adapter's push for it. So a channel put
back on the list, or added to it, is in doubt from the moment it is listed, and so is one a change
was on its way to the file for when an erase of the whole channel set the change aside, whether or
not the file held anything of it yet. Before the list first reaches the cache after a start, and
while an erased file is being replaced, nothing reaches the file at all, so nothing the live feed
told the server before then is taken as proof that a held message is current. Nor is anything a
polled provider's feed told it (`live_poll_seconds`): the poller publishes new messages and nothing
else, and the server refuses an adapter's push for a channel it polls, so no deletion or edit ever
arrives that way; only reads prove what such a channel still holds.

A pushed text may be cut short. A bridge sends the start of a message rather than the whole of it
when its live event carries no body, and nothing in the push says which it sent. So whatever text a
push brings, a new message's or an edit's, is held as possibly cut short, and is never counted as
one the cache would answer with until a read has brought the whole text: one that brings the same
text, whenever it began, or one that began after the push. A read that began no later than the push
and brings other text changes nothing, since it may be from before the edit, even when it says the
message was edited later than the cache knew: a push that does not say when the message was edited
leaves the cache knowing only when the version before it was. A pushed edit that is only the start
of the text a read brought does not replace it; but it may as well be the whole of an edit that cut
the end off, so the channel is then in doubt, as after a change left out. So it is whenever a pushed
edit is not taken: one older, by its edit time, than the text held, one seen no later than the read
that brought that text, or one of a message past the channel's age limit, which the cache still
holds, with its old text, until the hourly expiry takes it out.

Nor does anything pushed lift a doubt. A push says nothing of whether the change left out came
before it: an event sent again, or delivered out of order, can arrive after the deletion that took
its message out. So a message in doubt stays in doubt, whatever the live feed brings for it, until a
read that began afterwards has seen it. A read that began before the doubt arose does not vouch for
it either, though it brings the very text a push brought since and so proves that text whole.

### Whose reads fill it

* **A read-scope token never fills it.** The read token is the one pasted into a voice agent. No
  read it makes, by route or by MCP tool, writes anything to the file: no row, no coverage, no
  tombstone, no last-used time and no counter. A test runs a read-token session across every read
  route and tool, and finds the file unchanged.
* **What does fill it:**
  * reads made with the write token: the page's timeline in every view, with its catch-up
    deltas; `/messages`; `/page`; `/count`; a message by id, by the provider's own lookup where
    it has one; a digest; the to-do list; `resolve`; read-aloud's preparation; and the voice
    catch-up of a write-token session, a read of several channels at once included;
  * the live poller's reads;
  * every change the live feed publishes, offered before any page is sent it;
  * the messages this server posts.
* **The one change a read-scope request can set off is an erase.** Suppose a provider refuses a
  read of a channel, whoever made that read. The cache stops treating the channel as one it could
  answer for, at once and in memory. Ten minutes later the server reads the channel again on its
  own account, and only the same refusal erases what the cache held of it. That erase removes what
  was read and writes no text: a thread's erase leaves only the ids and times of its messages, so
  that a read landing late cannot bring them back. A reply also sent to the channel goes with its
  thread, so the channel no longer counts the moment it was written as held whole, until a read of
  the channel lists it again.
* **Rows belong to an account.** Nothing of a provider is filled until that provider's own client
  has said, in this process, which account it is, and the file agrees. Deletions are the
  exception: see "Deletions and edits" above.
  * The first time, the account is recorded.
  * A different account erases everything held from that provider before anything new is
    written.
  * No answer (a transport error, a 5xx) fills nothing. The server asks again after 5 seconds,
    doubling the wait each time up to 10 minutes.
  * A 401 from any operation suspends the provider: nothing of it is filled until its account
    answers again, asked every 10 minutes.
* **A claim needs the provider's word.** The cache may record a stretch of a channel as complete,
  and so delete what a listing of that stretch no longer carries, only when the provider said so:
  * a newest page whose `has_more` is false, for where the channel starts. A Slack thread's page,
    or a page of a Slack channel narrowed to one thread, is never taken as that: the client reads
    a long thread as one short page from its newest end, which says there is no more while older
    replies remain. Such a page vouches only for the stretch from its oldest message up;
  * a walk forward that was not cut short and found a message. A step a provider's own range read
    answered counts only when the provider said it reached the span's end, and a step that
    resumes after a message (`next_since`) only from the millisecond after that message's;
  * a `/count` walk that followed its own continuation, or a count made of a provider's own range
    reads that the provider said reached its `since`.

  A read that merely came back short proves nothing. A page with a `notice`, a page stepped back
  to, a pushed change, a message looked up by id and an empty page give rows only, and so does a
  bridge's answer to a read of several channels at once: nothing says it is the bridge's Flat
  list. A lookup that proves a message absent does not delete it either: it is the provider's
  word about the one place it looked. Slack's coverage is never complete, because its client
  omits a message that has no author.

  Slack's newest messages carry the replies Flat holds for the threads active among them
  (`#307 slack-reply-live`), and nothing in a reply says whether it was also sent to the channel.
  So a window holding a reply, read for `/messages`, the voice tools or the catch-up, is rows
  only, each reply kept in its thread alone. The live poller's walk lists the conversation's own
  messages and nothing else; the replies it reads apart are rows only, and claim nothing of their
  thread, since each thread is read from where the poller last stood in it.

### What answering from it does

With `serve = true`, two write-scope reads (the page's are write-scope) may be answered from the
cache at once instead of waiting for the provider (`#384 cache-serve`):

* **The page's newest timeline page** (the Main view, and the Flat view on a bridge; never a step
  back, a delta, the thread list, or one thread's page). The reader sees the newest messages the
  cache holds, stamped and marked as upstream ones, with `as_of` set to the newest of them, a
  generic forward cursor for what changes next, and a backward cursor of the server's own, which
  says only "older than the oldest message shown" (`#510 cache-serve-every-read`). However old the
  copy is, it is provisional only until its refresh lands. A step back with that cursor reads the
  provider's own newest page, offered to the cache as any newest read is, and walks back on the
  provider's cursors from there, at most four pages, until it reaches a message older than the
  oldest one shown; it answers with only those older messages and the provider's own backward
  cursor, so every later step is the provider's and older history is never stranded behind a
  served page. A walk that reads its four pages without reaching one (more has arrived since the
  serve than they hold) answers nothing yet, with a cursor of the same kind that goes on from where
  it stopped: a step back never hands the page a message newer than the ones it shows. The cursor
  is bound to its channel, view and thread, and the server keeps nothing for it. Each reload the
  rule allows is served, however many come in a row, except one made while the refresh of an
  earlier serve of the same page is still reading the provider: every served page has a refresh of
  its own to compare and correct it, so that reload goes upstream. (Until `#510`, a served page carried no backward cursor, and its
  view was not served again until a reader had been given the provider's own page, so reloads
  alternated between the cache and the provider: on a deployment, 51 of 100 servable reads in an
  hour were served.)
* **A channel's newest window** (`/messages` and its callers: the digest, the to-do list,
  bankruptcy, read-aloud's window), only while what it holds is as fresh as the window re-use
  the server already practises, and never on Slack, whose windows carry thread replies the cache
  holds only in their threads.

Each serve starts one background refresh: the same read upstream, under the caller's grant. Its
answer is compared with what was served (the counts below) and offered to the cache as any read
is; then, for a timeline page, each served message it proves changed — edited, or deleted — is
corrected on the page by a live update or deletion, the cache's own held copy being the
arbiter. A window's caller took a final answer and gets no correction; its refresh is what held
windows and later reads answer from. A refresh that fails is logged with counts only and leaves
the served answer standing until the next read — unless the failure is the provider refusing
the channel and the cache now refuses it too, when what was served comes off the page at once.

A read is served only when the rule that has been measured since `cache-fill` decides for it on
what the cache holds at that moment: the stretch complete and vouched for, nothing in doubt,
no text held only as a push brought it, and the provider's account checked against the file in
this process, so rows read as one account are never handed back as another's. A channel in
doubt — a change left out, an erase in flight, access in question — is never served. A provider's live feed vouches for what it has
not reported only while an adapter has actually pushed for that provider within the last hour;
`[ingest]` merely being on no longer counts. Everything not served goes upstream exactly as
before, the read token's reads included: read scope is not served in this build, because its
refresh would have no grant to fill under.

### What the cache would have served

Each read named above, and the ones still only measured — a message by id, the message a
summary is of, `/page`, `/count` — is **shadowed** whether or not it is served:

1. while the read (or a served answer's refresh) goes upstream, the cache is asked the same
   question, on the blocking pool;
2. the serving rule decides whether the cache would answer (with serving on, the page and
   window questions are decided on the request's path, within 300 ms, or the request goes
   upstream as before);
3. once upstream has answered, the two answers are compared.

Only a reader's read is asked: a page's, a tool's, a route's. The server's own reads — the live
poller's, the relist's, the backfill's — fill the cache and are never asked, so `asked` stays
where it is while nobody reads, however many reads the upstream timings count. And of a page's
timeline reads only a newest page is asked (a step back, the changes since a cursor and the thread
list are not), in a view the cache could answer: on Slack, Main and one thread's page, never Flat.

The shadow never writes. Read-scope requests are shadowed as well, and those write nothing
either. Counts are kept per consumer, in memory, from the moment the process starts:

* `asked`, `would_serve`, `served` (of those, the ones actually answered from the cache), and
  `needs_existence_check`: answered, but only after one call upstream to confirm the message
  still exists, as for Slack messages not re-checked within two hours;
* `misses` by reason: `off`, `blocked`, `suspect`, `gap`, `incomplete`, `stale_head` and
  `barrier`;
* `gaps`, a newest window's or page's `gap` misses by cause (`#510 cache-serve-every-read`), each
  counting the misses that had it, so one miss may count under several and they need not add up
  to `gap`: `no_head` (no read of the scope's newest end recorded), `partial` (a row held only as
  a push brought it), `above_head` (a row above the head that read listed: pushed, or posted by
  this server, since), `unlisted` (a row in the unsettled band that read did not list), `listing`
  (that read began listing above the part of the band the answer holds, having read fewer rows
  than the band spans) and `hole` (a hole in the coverage below the band). Measured on the
  loopback Slack fake (`measure_the_servable_rate_of_the_newest_timeline_page`), a message pushed
  and then asked for before any read of the channel is `partial` and `above_head` every time, 10
  of 10; with the relist reading the channel in between, the page is servable 10 of 10;
* `late`: an evaluation that read what a newer read had already written, so it gives no verdict;
* when the cache would have answered and upstream did too:
  * `compared` and `agreed`;
  * `missing_rows`, messages upstream listed that the cache lacked, written before the end of what
    the cache's answer claims: past the head the latest read of that scope's newest end listed,
    and past when that read began (plus a second for the two clocks). Rows the answer claimed to
    hold, each a wrong answer had it been served;
  * `stale_rows`, messages upstream listed that the cache lacked, written past the end of that
    claim but before the reader asked: what the rule's freshness lets a served answer leave out
    until the next read brings it. No difference, so `agreed` does not count them, but worth
    watching before serving is turned on;
  * `newer_rows`, the same, written after the reader asked, while upstream was being read: no
    difference at all;
  * `extra_rows`, messages the cache would have shown that the provider no longer lists. Each one
    would have brought a deleted message back;
  * `content_differs`;
* `latency`: how long each reader waited, by how the read was answered (`#502
  cache-serve-coverage`), as `n` and the 50th, 90th and 99th percentiles in microseconds:
  * `cache`: answered from the cache, timed from the ask to the cache's answer being ready;
  * `upstream`: answered by the provider, timed from the ask to the provider's answer, a serve's
    wait of up to 300 ms included. A served answer's refresh, which no reader waits for, is not
    timed;
  * `would`: answered by the provider though the rule would have served it, timed from the ask to
    the cache's answer being ready: what answering from the cache would have taken, where serving
    is off, the read is one this build only measures, or a serve did not go ahead (its evaluation
    took longer than 300 ms, or a refresh of the same page was still running).

  A read that failed is not timed, nor one counted `off` or `blocked` before the cache was read, so
  `n` may be less than `asked`.

  A comparison that finds any of these writes one log line: a warning for a difference, an `info`
  line when it found only stale or newer messages, at most thirty of each an hour (the next says
  how many were held back). It names the channel, the scope, the read reason, the window and the
  read it rests on, and each message by id, with its times as offsets from the ask, where the
  scope's coverage puts it, what offered it to the cache (`caller`, `stream`, `poller`,
  `refresher`, `backfill`, `own-post`, or `never`) and what the file holds of it. Never a word of
  text.

With a table but no file open, an ask counts as `off`. With no table, nothing is counted. An ask
the cache would never answer, such as Slack's Flat view, is not counted at all. An answer that
would hold a message only as a push brought it, possibly cut short, counts as a `gap` until a read
brings that message whole.

A Slack window upstream carries thread replies (`#307 slack-reply-live`), and the cache holds
them only in their threads. Where it would have served one, the replies upstream listed in the
stretch both answers cover count as missing rows. This build does not serve Slack windows at
all, as #297 cache-coverage-races requires of a serving build until it answers them from the
threads too; a Slack Main timeline page is the conversation's own history and may be served.

**When the provider fails or is slow** (`#611 timeline-read-failures`). With `serve = true`, a
page's timeline read the cache did not answer at once (a delta, All or a thread on Slack, a page
whose copy is not fresh enough to serve) goes upstream. When upstream fails it the way a provider
fails (rate-limited, unreachable, or an error of its own), or has not answered within
`timeline_fallback_ms` (ten seconds unless set), the cache answers in its place with whatever it
holds of the view's newest page, however old: Main, one thread, a bridge's All, and Slack's All
put together from Main and the newest replies the cache holds of each thread rooted on it. Never
a step back. Such a page carries
`refresh_failed` (a sentence saying why), `as_of` (when the scope's newest end was last read) and
no `settled_below_ms`, so the page lands the rows, proves nothing gone by their absence, and says
"Refresh failed · showing messages from HH:MM". A slow read upstream is not abandoned: it runs on
and fills the cache for the next read. An access answer (refused, forbidden, not found), a refusal
of this server's own, or an expired cursor is never hidden this way, and a read the cache holds
nothing for fails as upstream failed. Each stand-in logs one WARN line (`timeline_stand_in`).
A newest page whose refresh is already running for an earlier serve is served too, without a
second read upstream: that refresh corrects it.

**The right column and All's counts** (`#614 timeline-read-failures`). The page's `side` reads (the
thread list beside Main, and the side column's thread) and its `counts` read of All are made again
by the page itself, and nobody waits on them. With `serve = true` they give up at the first Slack
rate limit, and send nothing into a `Retry-After` already running, so the cache answers them at
once; one the cache cannot answer fails once `timeline_fallback_ms` has passed instead of waiting
out the provider (its read runs on and fills the cache). With serving off they wait as every read
does. Slack's thread list is stood in for too: the latest thread list read upstream (at most 30
minutes old) brought up to date with the cache's thread records, which every reply live ingestion
delivers moves forward: a thread with a reply since is the cache's copy, and a thread only the
cache lists is added only when its activity came after that read began. It carries that list's
`next_before` and notice, so "Older threads…" goes on from where it ended; from the cache alone it
has no way back. The page takes a `refresh_failed` thread list's cards without removing any it
lacks, and a `refresh_failed` counts read does not count as having read the replies the counts
outran.

With the channel live-fed (its provider polled, or ingestion on) and `serve = true`, the thread
list's `side` read is answered that way at once, without `refresh_failed`, while an upstream read
of the list answered within 30 minutes; past five minutes (`LIVE_FED_UPSTREAM_EVERY`) it also
begins the next upstream read of the list behind the answer, one at a time, for the reads after it
(`#617 cold-load-first-paint`: it used to make the side read itself go upstream and wait the whole
fallback for the scan). With no such read yet (after a restart) it goes upstream, the stand-in
behind it. The thread list used to scan up to ten pages of
`conversations.history` on every read, once a minute for each tab and channel: most of what kept
Slack's history limit spent, for what live ingestion had already delivered. "Older threads…"
(`reason=threads`) and All's `counts` read, which is sent because the page lacks replies the counts
promise, still go upstream.

**A cold load** (`#617 cold-load-first-paint`). A page's read on entering a view (`reason=enter`,
a newest page) waits 1.5 s on the provider (`FIRST_PAINT_WAIT`), not `timeline_fallback_ms`,
before the cache stands in for it: on Slack's All, which the cache never serves at once, a cold
load used to show "Loading messages…" for the whole fallback while the cache held the page. After
a page from the server's own copy the page reads again 3 s later, then 10 s, rather than at the
next poll (45 s); while that read is out its pill says "Showing messages from HH:MM ·
refreshing…", and it says "Refresh failed" only for a copy older than two minutes, without the
warning colour. A younger copy is simply "Updated HH:MM".

**Cache first** (`#622 cache-first-reads`). The owner, 2026-10-28: "I expect that there's really no
situation where my client directly cares about upstream slack at all. I just get a fast view of the
server." With `serve = true`, a page's read of a view's newest end, or of what changed since a
cursor (reasons `enter`, `poll`, `live`, `mutation`, `visible`, `reset`, `replay`, `pull`,
`expired`, `side`), that the serve rule does not answer is answered from the cache at once whenever
the cache has listed the view's newest end at least once: Main, All (Slack's put together from Main
and the replies the cache holds of each thread), one thread, and Slack's thread list. The page
carries `refresh_failed` (saying it is the server's copy while the provider is read) and no
`settled_below_ms`, as a stand-in does, so the page lands the rows, removes nothing by their
absence and reads again 3 s and 10 s later. Its `as_of` is when the copy was last brought up to
date: the later of the cache's latest listing of the view's newest end and the latest upstream read
of the view that answered, so the pill says "Updated" while reads behind succeed and "Refresh
failed" once they have failed for two minutes. The read upstream it stands for begins behind the
answer, one per view at a time (a read already running is not doubled), giving up at the first rate
limit, and fills the cache; rows it proves edited or deleted are put right on the page by live
event. How it ended is kept for 15 s (`LANDED_KEPT`) for the one next read of the same view from the
same cursor, the page's own soon read: the provider's page, which proves what it lacks and moves
the page's cursors and cover; or a failure the cache may not hide (an expired cursor, an access
answer), which that read answers with as it would have read it itself. So a cold load costs one
round trip to this server, and the provider's page lands a few seconds later. Upstream goes first,
with the waits above, for a view the cache has never listed, "Older threads…" with no way back
known, the reads that place a live message's thread (`place`, `reply-place`: they ask the provider
what this server does not know), a channel narrowed to one Slack thread, and the server's own reads.
The access line of every request says where its read was answered from (`served_from`: `cache` by
the serve rule, `cache-first`, `cache-older`, `landed`, `live-fed`, `upstream`, `stand-in`; for
speech preparation `held` or `fetched`) and what it asked for (`read_view`: `flat`, `main`,
`thread`, `threads`; `read_cursor`: `newest`, `after`, `before`, or `before-served` for a step back
from a page this server answered from its cache) beside its `millis`.

**Never complete while something may be missing** (`#708 vt-live-push`). The owner, 2026-10-30:
"slow to refresh is one thing, but a partial refresh, even when I reload the page, is pretty bad."
Every answer from the server's copy (cache first, stand-in, live-fed) is checked before it goes
out. A thread whose root counts more replies than the cache holds, or a channel whose latest live
read failed or left thread replies unread, or whose event stream lost records, came back after a
silence, or announced a message that could not be applied, is answered with `refresh_failed`
saying which. Its `as_of` is then no later than what the copy is known complete to: the thread's
latest listing (its root when no listing reached it), or the start of the channel's last live read
that ended well. It is never dated by when its rows were last seen, so the page says "Refresh
failed · showing messages from …" rather than "Updated" a minute ago. A channel's mark clears only
when a live read that began after the mark ends well. After a restart, the poller's first read also
asks for every thread on the newest page whose root counts more replies than the cache holds. That
thread is read from its root on the next tick, and replies the cache already held come back as
known, not as news, instead of being taken as read to where the root stands.

**Older pages and counts from the cache** (`#650`). Live after `#622`, every step back walked Slack
from its newest page (2.6 s, once 21 s), because every newest page came from the cache with this
server's own backward cursor; and one open page stepped back after every 45 s poll: its view's
whole history fitted one page, the copy said there was more, the page at the top of its list took
the step on the poll's redraw, Slack said there was nothing, and the next poll's copy said there
was more again. Now a step back from a page the cache answered is answered from the cache when its
coverage claims prove the step whole (from its oldest message up to the page's, or from the
scope's start when the step is short), with this server's cursor again when more is older
(`served_from="cache-older"`); Slack's All is put together as its stand-in is, and carries
`refresh_failed` like it. A page the cache holds from the view's start (claims from the scope's
start, which only a channel with no age limit has, and nothing more held below) says
`has_more: false` with no cursor, so the page has nothing to step back to. The provider's step is
read behind the answer, giving up at the first rate limit and one per view at a time, only when its
claims were listed more than 15 minutes ago and the step lies within the walk's four pages of the
newest end. A step the claims do not prove walks the provider as before. All's `counts` read, and
the newest page an `older` or `search` step reads for its cursor, are answered from the cache first
like the page's other newest reads; the page asks for counts once more 10 s after a counts answer
from the copy that left its counts outrunning, which takes the read made behind it.

**Read aloud from the cache** (`#622`). Speech preparation (`POST /speech/prepare`) and a message's
`/speak` take a message the cache holds whole (no text a push brought that no read proved) before
fetching it, for the write scope with `serve = true`, under the serve rule's gates other than
freshness; the thirty-second read-ahead memory still goes first. Its log line counts `cache_hits`
beside `recent_hits` and `fetches`. Live, 2026-10-28, before this: one threaded message the page had
drawn more than thirty seconds earlier took 9 s from tap to sound, all of it the Slack fetch.

**Slack calls, once a minute** (`#614`). One INFO line (`consumer="slack_calls"`) says what Slack
was sent since the last one: `sent`, `limited` (answers that were a rate limit) and `refused`
(requests failed as one without being sent), and `by_method` and `by_caller`
(`conversations.history:side=12,live-poll=6,poll=3; …`, by read reason). It is written by the
first call a minute or more after the last line, so a quiet minute writes none, and `window_s`
says how long it covers. The live poller's reads say `live-poll`. `writes` and `reads` split
`sent` (a write is a post, a read mark, or the read a post makes first), `limited_writes` counts
the rate limits writes were answered with, and `paused` (with `paused_by_method`) counts the
refusals that were reads given way to writes while Slack was limiting (`#699 vt-send-priority`).

**One Slack budget, shared by priority** (`#611 timeline-read-failures`, `vibe_talk::slack::budget`).
Slack limits each Web API method per workspace (`conversations.history` and `conversations.replies`
are tier 3, about fifty a minute), and every reader spends the same allowance. Every request is
counted against its method over the last minute, with its priority, from its read reason: a
write first (see "Writes first" below), then a person's request (the page's reads, speech, a voice
agent's tools, and anything untagged), then live work (the live poller, relist, the probe), then thread naming and summaries, then backfill and the
shadow's check. Once Slack has answered a method with a `Retry-After`, nobody sends it again before
that runs out: every request waits within its own budget, except crawl work, which fails at once and
is tried again later. Backfill holds off a method while everyone else has sent 25 of it in the last
minute (`ChatClient::crawl_hold`), so `backfill = "full"` takes only what is left over, within its
own `backfill_requests_per_minute`; while the page is busy it may make no progress at all. Nothing
but crawl work is refused by a count.

**Writes first** (`#699 vt-send-priority`). A transport in front of Slack may limit the account as
a whole, one bucket for every method and every host, so a refused read means the next post is
refused too. Live, 2026-10-29: one send took 35 s, 30 of them its own read of the thread it went
into, refused three times behind a ten-second `Retry-After` while background reads kept the bucket
empty. Now a write (`chat.postMessage`, `conversations.mark`, and a post's own read first) never
waits out a `Retry-After` another request was given, and when refused tries again after 0.25, 0.5,
1, 1 and then 2 s (never longer than it was told), up to twelve times within the 30 s budget; an
answer clears the `Retry-After` its method was under. A reply goes into a thread without reading it
first when a read returned that thread's root, with its replies, in the last two minutes (a removed
root with replies leaves a tombstone, which the read before a post accepts too). While Slack is
limiting (a rate limit on any method in the last minute), `conversations.history` and
`conversations.replies` reads give way, failing at once without being sent where they pause:
naming, summaries and crawl work pause (a refused naming read pauses naming in its channel for ten
minutes, as before); live work (the live poller, relist, the probe) makes one try, never waiting
out a `Retry-After`, and pauses while a post is in flight; a read the message cache answers in
Slack's place is answered from the cache alone; and a person's read waits up to 10 s for a post in
flight before it goes. A paused read is told to try again in at most 10 s. Author and channel
lookups are never paused.

Every request that answers a 5xx logs one WARN line beside its access line (`server error`): the
error code and detail it answered with, its `read_reason`, and the upstream operation that last
failed while it was served, with that operation's outcome, time and request count.

### The backfill

`#453 cache-backfill`, `#595 cache-full-history`. The server's own reads of each cached channel's
history: what fills the cache beyond what readers happened to read, and what keeps what it holds
true.

**What the re-reading is for.** A provider's event stream carries new messages as they are
written. It does not carry edits, deletions, or other bots' posts, and while an adapter is
reconnecting, or the server is down, it carries nothing at all. The relist ([Stream
records](#stream-records)) reads each channel's newest page every `[ingest] relist_seconds`, which
catches what changes at the newest end. An edit of yesterday's message, a deletion last week, or a
post the stream missed while it was away is found only by reading those older pages again. And the
cache must find it: a held row that no read aware of edits and deletions has seen within a week is
erased (see "Deletions and edits"), so that a message deleted upstream never outlives its deletion
here by more than a week.

**The choice made at setup.** `[message_cache] backfill` says how far back the server gathers each
channel's history:

| `backfill` | What the server reads | When to choose it |
|---|---|---|
| `recent` (the default; `adaptive` is its earlier name) | The last `recent_days` (by default `max_days`, as far back as before) of each cached channel, re-read in tiers. | A server whose readers look at the last days, as before. |
| `full` | The same, and each channel's **whole history**, walked back to its beginning at a steady pace, resuming after a restart, and walked again every `full_cycle_hours` (72). | A new server for a workspace that has been running for months, whose search should find anything ever said in its channels. |
| `off` | Nothing; the cache holds only what readers' reads brought. | |

**The tiers.** Each walk reads one cached channel's own timeline from its newest page back through
older ones, offering each page to the cache under the backfill's own grant, until the provider says
nothing is older, the pages reach the walk's floor, or 20 pages have been read. The whole walk is
then offered as one listing of the channel's own timeline as of when it began, which is what proves
the span its older pages cover (a walk with any page from an older copy, or with a notice, offers its
rows only).

* **The hot walk** re-reads the last `rewalk_hot_hours` (24) every `rewalk_hot_minutes` (60). It
  also runs at once for every channel a stream feeds when the stream says it lost records, and when
  a stream record arrives after 30 minutes with none: the adapter may have reconnected, and a quiet
  workspace and a lost connection look the same from here, so a quiet spell costs one hot walk.
  The silence is counted over every stream the server is sent, not per adapter: with two adapters,
  one that goes quiet while the other is busy is not noticed.
* **The recent walk** re-reads the last `recent_days` every `rewalk_recent_hours` (24), and when
  the server starts, which covers whatever happened while it was down. `recent_days` defaults to
  `max_days`, so the recent walk reaches as far back as the single walk it replaced; under `full`
  it defaults to 14, the full walk reading everything older. A recent walk counts as a hot walk
  too.

It reads one page at a time, at least a second apart, and only while the provider has had nothing
else running for two seconds: a page, the poller and a voice call always go first. Its reads are
counted under the read reason `backfill`.

What the tiers cost, measured on the loopback Slack fake (`tests/slack_live_ingest.rs`,
`measure_backfill_reads_a_day_before_and_after_the_tiers`: a day of a channel that already holds 30
days, with `max_days = 14`, pages of 50, the walk a start makes left out), against the single walk
they replaced (back to `max_days`, at most 20 pages, every six hours):

| Channel | Before: 14 days every 6 h | After: 24 h hourly, 14 days daily |
|---|---|---|
| busy, a message every 5 minutes | 80 pages a day (240 calls of 20 rows) | 158 pages a day (474 calls) |
| quiet, a message every 2 hours | 16 pages a day (48 calls) | 27 pages a day (81 calls) |

So the tiers roughly double the backfill's reads, and in return the last day is checked every hour
rather than every six. `rewalk_hot_minutes = 360` and `rewalk_recent_hours = 6` give the old single
walk back.

**The full walk** (`backfill = "full"`) reads each channel back to its beginning: its newest page,
then one step back at a time with the provider's own continuation, each page offered as a listing
of the stretch between its oldest message and the step before it, so that the walk proves its span
page by page. Each thread a page shows with replies is read whole, page by page, before the walk
steps back again; a thread whose read fails three times is left for the next walk, and that walk
does not make the channel complete. Where the walk
stands is kept in the cache file, and a restart resumes it there as long as the cache still holds
the stretch it stopped at (an erase of the channel, eviction, or a stop of more than a week takes
that away, and the walk starts again from the newest page), and the provider still takes the
continuation: one that fails twice in a row (a Discord cursor lives five minutes and not across a
restart) starts the walk again from the newest page. A provider's full walk stays on one channel
until that walk is over, so its continuations are used while they are fresh. Its pace is at most
`full_reads_per_minute` (6) reads a minute of each provider, its threads' reads included, only
while the provider is otherwise idle. The pace counts this server's reads, not the provider's
calls: a read of a Slack channel's history is usually one call of `conversations.history` and a
thread's one of `conversations.replies`, which keeps 6 a minute well inside Slack's tier 3 (about 50
calls a minute) and Discord's per-route buckets, but a page made mostly of system events, or a
thread of hundreds of replies, can take several calls. Its reads ask for 100 rows.

Because every held row must be read again within a week, the full walk does not stop at the
beginning: the next walk of a channel begins `full_cycle_hours` (72) after the last began. A walk
that takes longer than a week cannot keep the oldest history held, and its diagnostics say so
(`last_cycle_hours` above 168): raise `full_reads_per_minute`. A channel is **complete** once a
walk has reached its beginning, and stays so while the latest walk to reach it began less than a
week ago: everything read since is newer than that walk's start, and everything older was read by
it. A walk any of whose reads proved nothing (a page from a copy the provider could not bring up to
date, or with a notice; a thread given up; a continuation that did not move) reaches the beginning
without making the channel complete (`cycle_gaps` in the diagnostics), as does a page the cache had
no room to queue until it is read again. What the walk cannot see, it cannot count: a Slack thread
the client narrows to a short page is taken as read. There is no age limit under `full` unless `max_days` sets one (up to 36500), and then a channel
is complete once the walk is past its limit. `max_megabytes` (up to 16384 under `full`) bounds the
file, and the full walk waits while the file is above 85 % of it, so the cache's own eviction, which
starts at the bound, does not take back what the walk just read.

**Each channel's own mode** (`#602 history-settings-and-limits`). The owner, 2026-10-27: "I
assume it is a per channel setting? I think we should expose it under the channel pane in
settings." `backfill` is the server's default; a channel may have its own, `recent` or `full`,
chosen in Settings › Channels under **History saved on the server** and kept in the store (step 23,
`history_modes`), so `recent` takes a busy channel out of the full walk on a server set to `full`,
and `full` gathers one channel's whole history on a server set to `recent` (within `max_days`,
which still bounds what is kept: under `recent` it defaults to 90). `off` stays the operator's:
with `backfill = "off"` no channel's choice makes a read. The same box shows the channel's
progress, read from `GET /api/v1/channels/{id}/history` every 30 seconds while Settings is open:
how many messages are saved and back to when, whether it is complete, the oldest message the walk
under way has reached, its pages an hour, how long until it reaches the beginning (from the length
of the last walk that did, so a first walk has none), its place in the queue, and why it is paused.

**Read older messages next.** `POST /api/v1/channels/{id}/history/prioritize`, the box's **Read
older messages next**, and later search's "Search further back", put a channel at the front of the
backfill's queue: its walk into older history runs before any other channel's of the same provider,
whatever its mode, at the provider's `backfill_requests_per_minute` rather than the gentler
`full_reads_per_minute`, and still only while nothing else is reading the provider and while no
rate limit says otherwise. It leaves the queue when its walk reaches the beginning; a channel whose
last walk reached it less than a week ago has nothing further back and leaves at once. The queue
is in memory: a restart forgets it, and the walk goes on in its usual order. A channel of `recent`
mode walked this way is not walked again, so its older rows are erased a week later by the
revalidation rule, as any row not read again is.

**Rate limits.** The owner, 2026-10-27: "We need to have some rate limiting on our crawling because
we don't want to get rejected by the upstream Slack or Discord service." What each service
publishes, read 2026-10-27:

| Service | What it allows | What it does past that | Source |
|---|---|---|---|
| Slack | `conversations.history` and `conversations.replies` are tier 3: 50+ requests a minute per method, per workspace, per app, with sporadic bursts; Slack suggests designing for about one request a second per method | HTTP 429 with `Retry-After` in seconds, for that method in that workspace only | <https://docs.slack.dev/apis/web-api/rate-limits/>, <https://docs.slack.dev/reference/methods/conversations.history>, <https://docs.slack.dev/reference/methods/conversations.replies> |
| Slack, since 2025-05-29 | Commercially distributed apps not in the Slack Marketplace, created after that date or newly installed: both methods 1 request a minute and at most 15 messages a request. **Internal customer-built (custom) apps are not affected** (50+ a minute, up to 1,000 messages a request); Marketplace apps and existing installations neither | as above | <https://docs.slack.dev/changelog/2025/05/29/rate-limit-changes-for-non-marketplace-apps>, clarified <https://docs.slack.dev/changelog/2025/06/03/rate-limits-clarity/> |
| Discord | 50 requests a second per bot, all routes together; per-route buckets (per channel for a channel's messages) given by `X-RateLimit-Limit`, `-Remaining`, `-Reset`, `-Reset-After` and `-Bucket` | HTTP 429 with `retry_after` (seconds, fractional) in the body, `Retry-After`, and `X-RateLimit-Scope` (`user`, `global` or `shared`). An address that makes **10,000 invalid requests (401, 403, or 429 not of the `shared` scope) in 10 minutes is banned from the API for a while** | <https://discord.com/developers/docs/topics/rate-limits> |
| Google Chat (through a bridge speaking Discord's protocol) | Per project, 3,000 message reads a minute; per space, 15 reads a second shared by every app in it | HTTP 429; truncated exponential backoff (1, 2, 4 … seconds plus up to a second of jitter, up to 32 or 64 seconds) | <https://developers.google.com/workspace/chat/limits> |

A custom Slack app made for its own workspace, as this server's is, keeps tier 3. What the
backfill does, all of it, for every provider:

* **A ceiling of its own.** Every request a backfill read sends a provider, its walks together, counts against
  `[[providers]] backfill_requests_per_minute` over a sliding minute, counted in the requests each
  read actually sent (one read can send several: a page of system events, a long thread): 20 for
  Slack (two fifths of tier 3's per-method minute, history and replies together, leaving the rest
  to the page's own reads, the relist and the poller), 30 for a Discord-protocol provider. A read
  is not cut off part way, so one long read can carry a minute past the ceiling; the next waits. The full walk keeps to its own
  `full_reads_per_minute` inside that, and every read waits until the provider has been idle for
  two seconds.
* **No waiting inside a read.** A read a person is waiting on waits out a rate limit as the
  provider asks, within a bounded budget: Slack's `Retry-After`, Discord's fractional `retry_after`
  before its rounded header, a known-empty Discord bucket waited out rather than spent, and a
  whole-token limit stopping every route (`src/discord/ratelimit.rs`, `src/slack/client.rs`). A
  backfill read does not: at its first 429, or a Discord bucket known to be empty, it ends without
  sending again, and the backfill holds off the provider as below.
* **Backoff after a failure.** A backfill read that fails anyway in a way that may pass (a rate
  limit the client could not wait out, a 5xx, a timeout) holds every backfill read of that provider
  for the longer of what the provider asked and an exponential backoff from 30 seconds, doubling to
  30 minutes, plus up to a tenth of jitter; the next read that succeeds resets it. A refusal of one
  channel (a 403) holds only that channel.
* **The route under pressure is yielded entirely.** Any rate limit on a read route the backfill uses
  (`conversations.history`, `conversations.replies`, or any Discord route), whoever's request it
  answered, keeps the backfill off the provider for five quiet minutes after the latest one, however
  short the `Retry-After`; so does a reported quota at its last request or two
  (`X-RateLimit-Remaining`), until it resets. This is what the live instance needed: after it
  switched to `full` on 2026-10-27, Slack answered the route with `Retry-After: 1` again and again
  until the page's own reads gave up after five attempts (the hourly profile's failed operations
  went 55, 96, 176 an hour, with 142 rate-limited timeline reads), and a crawler that resumed after
  each one-second wait kept the bucket full. The page's reads, the relist and the poller always
  come first.
* **Never near Discord's ban.** The Discord client counts every 401, 403 and counted 429 over a
  sliding ten minutes; the backfill holds off from 250 of them, and from 5,000, half Discord's
  limit, the client sends nothing at all, answering every request as rate-limited until the count
  has fallen.

The diagnostics' `cache_history` says how it stands: `providers` (each provider's ceiling, its
backfill requests in the last minute, and any hold with its reason and end) and `pressure` (the rate
limits each provider answered in the last ten minutes, by route, whoever asked, how long the
backfill still holds off, and Discord's invalid-request count). Settings' history line says
"Paused for 4 minutes: the chat service is limiting requests."

**How the file is laid out, and what a full history costs.** SQLite stores the text as written:
nothing in the file is compressed. Measured read-only with `vibe-talk cache-stats` on the live
store, 2026-10-27 (2,437 messages of a Slack workspace, 20.4 MB plus a 4.2 MB `-wal`, 8,366 bytes a
message):

| Object | Bytes | A message | What it is |
|---|---|---|---|
| `message_fts_data` | 10.6 MB (52 %) | 4,363 | the trigram full-text index, with positions (`detail = full`), more than twice the 1,686 bytes of search text it indexes |
| `message` | 8.9 MB (44 %) | 3,662 | the rows: 907 bytes of text, 1,686 of search text (author, text, the drawn text where it differs, link addresses), a little JSON, and SQLite's row overhead |
| everything else | 0.5 MB | ~200 | the scope, time and thread indexes, coverage, threads, the walk's record |

**Cache schema 5 drops the index's positions** (`detail = none`). Measured on 20,000 messages
shaped like the live store's (`tests/cache_bench.rs`, `measure_layout_and_compression_options`:
931 bytes of text and 1,830 of search text a message; 7,860 bytes a message before), the index goes
from 4,386 to 601 bytes a message and the file from 150 MB to 78 MB (4,071 bytes a message), and a
search through it is as fast (a rare word 0.14 to 0.23 ms, a common one 1.4 ms, by every shape). A
search asks the index for the rows holding every trigram of each term (FTS5 refuses a phrase
without positions) and matches each candidate again in Rust, as every search already does, so its
answer is the same: for "release", 219 candidates and 201 true matches. The step rebuilds the index
from the rows in place, with no refetch: about 3.5 s for those 20,000 messages, once, when the new
build first opens the file. Older builds still use the file. The pages the old index held are
returned to the filesystem by the writer's hourly incremental vacuum.

**The search text is the page's haystack, folded** (`#604 server-side-search`): the author, the text
the message draws (a line end at each block's edge, as the page reads it) and its web links'
addresses, case, accents and runs of white space folded exactly as the page and the query fold them,
and no Markdown source. On the same 20,000 messages the column goes from 1,830 to 897 bytes a
message, the index from 12.0 to 9.5 MB and the file's bytes in use from 78.5 to 68.2 MB
(`measure_folded_search_text_rebuild`). A search whose terms every match must hold are rare in the
channel now asks the index for the rows whose text holds them all (`LIKE`, which the trigram index
answers without positions) and tests only those; anything else, and every search while the column is
being rebuilt, scans. A build with the new rules rebuilds the column in the background as it opens
the file: about 11 s for those 20,000 messages, in steps between batches, then the index built afresh
from the column in one transaction (1.5 s; rewriting rows deletes their old entries by marker, and
under `detail = none` those outlive the compaction, leaving the index at 27 MB; #613
fts-marker-residue). Older builds rebuild it back to their own rules, by marker and without that last
step, so after a rollback the index stays larger until a build with these rules opens the file again;
answers are right throughout. A search driven by the index counts every capped row in the stretch it
searched (`capped`), since the index never offers one whose term lies past the cap.

The other cheap ways, measured on the same corpus:

| Way | Saves | Taken |
|---|---|---|
| `detail = none` (cache schema 5) | the index 86 %, the file 48 % | **yes** |
| `detail = column` | the index 61 % | no: `none` is smaller, and a search needs neither |
| `columnsize = 0` | 0.2 % of the file | no: not worth a rebuild |
| `optimize` (the index in one segment) | 0.6 % | no; the writer merges as it goes |
| zstd of each row's text, in the server | text 898 → 503 bytes a row (56 %), 372 with a trained dictionary (the corpus is this README cut up, which flatters a dictionary): about 10 % of the file. The search text must stay plain for the index to be rebuilt and scanned | no: a dependency and a decode on every read for a tenth |
| `VACUUM`, `auto_vacuum` | nothing: the file is `auto_vacuum = INCREMENTAL` and the writer returns free pages hourly (the live file had 15 free pages of 4,993) | already |
| **zstd in the filesystem** (btrfs) | 74 %: the 78 MB file takes 20 MB on disk | **recommended for deployment**, below |

At the live store's rate (about 308 messages a day), a year is about 112,000 messages: about
460 MB of file at 4.1 KB a message, and about 120 MB on disk with the filesystem's compression. Set
`max_megabytes` (which counts the file, not its blocks on disk) to about 4.1 KB times the messages
the channels hold, with room to spare.

**Filesystem compression.** The owner, 2026-10-27: "if SQL doesn't support it out of the box,
maybe compression in the file system is the easiest way". On btrfs it is, with one catch that
matters: **the mount option `compress=zstd` does not compress a SQLite file.** It is a heuristic,
and SQLite writes a page or two at a time; a small write that does not shrink makes btrfs mark the
whole file "do not compress" (`lsattr` shows `m`), for good. The live store's file was stored
uncompressed that way on a filesystem mounted `compress=zstd:3`. Setting compression on the
directory instead makes it stick:

```sh
# With the server stopped. DIR holds [message_cache] path; FILE is the cache file in it.
btrfs property set DIR compression zstd      # new files there inherit it: a -wal, a re-created cache
btrfs property set FILE compression zstd     # the file itself; this clears btrfs's own "m" mark
btrfs filesystem defragment -czstd FILE      # rewrite what it holds, compressed
compsize FILE                                # "Disk Usage" against "Uncompressed"
lsattr FILE                                  # "c": compression set; "m" would mean none
```

Measured on the 20,000-message corpus in a directory set that way: the file the cache's own writer
built took 20 MB on disk of 78 MB (26 %), with no VACUUM to help it; the same fill in an ordinary
directory of the same `compress=zstd:3` filesystem was marked `m` and took all 78 MB. Filling it
took 8.06 s compressed and 8.27 s not, and searches the same, on a host at load 78 to 100: no cost
that could be measured. It is safe: btrfs compresses beneath SQLite, copy-on-write and checksums
stay on, and `fsync` means what it meant; the `-wal` and `-shm` files are compressed too, and gain
little. Do not set `nodatacow` (`chattr +C`) on that directory, which turns compression and
checksums off. Two costs to know: a page written alone may be stored uncompressed (a small write
that does not shrink), so the ratio slips as the file is rewritten; run the `defragment` line again
now and then (weekly is plenty) to restore it. And `defragment` unshares the file's blocks from any
snapshot that holds them, so a snapshotted file takes its full size once more. Elsewhere: ZFS
compresses with `compression=zstd` on the dataset, and ext4 and xfs not at all.

What it does and does not buy for serving, measured on the loopback Slack fake
(`tests/slack_live_ingest.rs`, module `measure`, ten rounds of "a message arrives through the
stream, then a reader asks for the newest Main page"): the shadow counted the newest page servable
0 of 10 times filled only by reads and pushes, 0 of 10 with the backfill alone, and 10 of 10, all
agreeing with upstream, once the relist read the newest page after each arrival. Every fill-only
miss was a `gap`: the pushed row sat above the head the last read listed, held only as the push
brought it. The newest page needs the relist; the backfill gives the older history depth a step
back into the past, a count, a summary, or a search reads.

### Diagnostics and logs

**Status.** Client-config (to the write scope only) and the switch routes carry `{available,
enabled, reason?, bytes, messages, channels, oldest_covered?, max_days, max_megabytes}`, measured
at most once every 30 seconds. When no cache is open, `reason` says why, as a code and never a
path:

| `reason` | Why no cache is open |
|---|---|
| `config_disabled` | the configuration says `enabled = false` |
| `switched_off` | the owner turned it off |
| `switch_unreadable` | the sidecar could not be read |
| `switch_unwritable` | the sidecar could not be written, so the file could not be registered before it opened |
| `sqlite_unsupported` | the linked SQLite lacks something the cache needs |
| `foreign_file` | the path holds a file this server did not make; it is left alone |
| `locked` | another process, or another handle, holds the path |
| `filesystem` | the directory or the file could not be created, or is not private |
| `sqlite` | SQLite failed |
| `not_open` | none of the above has been recorded |

**`GET /api/v1/diagnostics`** gains a `message_cache` section when the configuration has a table:

```jsonc
"message_cache": {
  "available": true, "enabled": true,
  "bytes": 18874368, "messages": 6120, "channels": 9, "tombstones": 41, "intervals": 57,
  "covered_days": 31.5,      // days of each channel's own timeline covered, summed over channels
  "stats": {                  // what the writer has done since the file opened
    "ops_applied": 15210, "ops_dropped": 0, "bytes_dropped": 0, "ops_stale": 3,
    "ops_unrouted": 0, "ops_failed": 0, "batches": 2210, "rows_written": 9800,
    "orphans_sent": 12, "orphans_dropped": 0, "…": "…",
    "batch_us": { "count": 2210, "p50_us": 1500, "p99_us": 24000, "max_us": 31000,
                  "octaves_us": [[1024, 1900], [16384, 310]] }
  },
  "providers": [ { "provider": "slack", "verification": "verified" } ],
  "blocked": 0,               // channels and threads not answered for while access is in doubt
  "shadow": [
    { "consumer": "messages", "asked": 410, "would_serve": 120, "served": 0, "needs_existence_check": 0,
      "misses": { "off": 0, "blocked": 0, "suspect": 0, "gap": 30, "incomplete": 0,
                  "stale_head": 260, "barrier": 0 },
      "gaps": { "no_head": 0, "partial": 24, "above_head": 26, "unlisted": 2, "listing": 1,
                "hole": 0 },
      "late": 0, "compared": 120, "agreed": 118, "missing_rows": 2, "stale_rows": 1,
      "newer_rows": 1, "extra_rows": 0, "content_differs": 0,
      "latency": { "cache":    { "n": 0,   "p50_us": 0,       "p90_us": 0,       "p99_us": 0 },
                   "upstream": { "n": 410, "p50_us": 1601000, "p90_us": 2205000, "p99_us": 5480000 },
                   "would":    { "n": 120, "p50_us": 410,     "p90_us": 900,     "p99_us": 2100 } } }
  ]
}
```

**`cache_history`**, a section of its own beside `message_cache` (`#595 cache-full-history`),
says how the backfill stands: its mode and intervals, whether the full walk is waiting for room
under `max_megabytes`, the file's bytes per message, and for each cached channel, by id and label
as the channel checks name it, what the cache holds and how far its history goes:

```jsonc
"cache_history": {
  "mode": "full", "recent_days": 14, "rewalk_hot_hours": 24, "rewalk_hot_minutes": 60,
  "rewalk_recent_hours": 24, "full_reads_per_minute": 6, "full_cycle_hours": 72,
  "bytes_per_message": 4100,          // the whole file, over the messages it holds
  "providers": {                      // each provider's backfill pace (#602)
    "slack": { "requests_per_minute": 20, "requests_last_minute": 4, "failures": 0,
               "held_until_ms": 1793151000000, "held_because": "provider_signal" } },
  "pressure": {                       // rate limits answered lately, whoever asked (#602)
    "slack": { "limited_last_10_min": 9, "crawl_hold_s": 241,
               "routes": { "conversations.history": { "limited_last_10_min": 7, "last_limited_s_ago": 59 },
                           "conversations.replies": { "limited_last_10_min": 2, "last_limited_s_ago": 300 } } } },
  "channels": [
    { "channel": "C0123456789", "label": "team", "mode": "full",   // its own mode, else the server's
      "mode_override": "full", "queue_position": 0,                 // when set, and when asked for
      "messages": 9120, "content_bytes": 8330000,
      "oldest": "2025-01-14T09:30:00Z", "newest": "2026-10-27T20:18:41Z",
      "complete": false,              // every message back to the beginning is held
      "walking": true, "reached": "2025-06-02T11:04:00Z",   // the full walk under way, and how far
      "cycle_pages": 41, "cycle_gaps": 0, "pages_per_hour": 312.4,
      "days_per_hour": 46.1,          // a first walk's pace: history gone back per hour
      "last_cycle_pages": 96, "last_cycle_hours": 0.4,      // the latest walk that reached it
      "eta_hours": 0.2 }              // from that walk's length and this one's pace
  ]
}
```

The cache status in client-config carries a `history` summary, in counts and words like the rest
of that status, never naming a channel: the mode, how many channels the server holds and how many
of them whole, the oldest message a full walk under way has reached, and whether the walk is
waiting for room. Settings says it under the switch ("Complete history of 2 of 3 channels.
Gathering older messages, back to Mar 2 so far."), and once every channel is whole, a search the
browser's own messages do not answer says the server holds the complete history of the channel.

What the fields mean:

* **Drops.** `ops_dropped` and `bytes_dropped` count offers the writer's 32 MB queue had no room
  for. Each drop also leaves that channel in doubt, as a change left out does (see "Deletions and
  edits"), until later reads have seen again what it holds.
* **Stale and unrouted.** `ops_stale` counts what reads offered after an erase had overtaken
  them. `ops_unrouted` counts offers for a channel that is not on the list.
* **Batches.** `batch_us` gives how long the writer's batches take.
* **Providers.** `verification` is `verified`, `unverified` or `suspended`.
* **Shadow.** `shadow` lists every consumer: `messages`, `digest`, `todo`, `bankruptcy`, `speech`,
  `message_by_id`, `summary`, `page`, `count` and `timeline_fallback`.
* **Memory only.** The figures restart from zero with the process.

**Every hour, one `info` line** gives the same figures, as totals since the process started, with
the shadow's counts and misses summed over consumers, and its latencies per consumer in
`read_timings`, one entry for each consumer and way of answering that timed a read (`none` when
none did), in milliseconds, and its `gap` misses by cause per consumer in `gap_causes`, one entry
for each consumer that had any (`none` when none had):

```text
INFO vibe_talk::cache::sink: message cache figures since this process started available=true enabled=true bytes=18874368 messages=6120 channels=9 covered_days=31.5 ops_applied=15210 ops_dropped=0 … batch_p99_us=24000 orphans_dropped=0 providers_verified=1 providers_suspended=0 blocked=0 shadow_asked=410 shadow_would_serve=120 … shadow_extra_rows=0 shadow_content_differs=0 shadow_miss_off=0 shadow_miss_blocked=0 shadow_miss_suspect=0 shadow_miss_gap=30 shadow_miss_incomplete=0 shadow_miss_stale_head=260 shadow_miss_barrier=0 read_timings="timeline_fallback cache n=81 p50_ms=0.6 p90_ms=1.4 p99_ms=3.2; timeline_fallback upstream n=182 p50_ms=2650.1 p90_ms=4352 p99_ms=9216; messages upstream n=410 p50_ms=1601 p90_ms=2205 p99_ms=5480; messages would n=120 p50_ms=0.4 p90_ms=0.9 p99_ms=2.1" gap_causes="messages no_head=0 partial=24 above_head=26 unlisted=2 listing=1 hole=0"
```

So how answering from the cache changes a read's latency is read off one consumer's entries: its
`cache` (or, where nothing is served, `would`) percentiles against its `upstream` ones.

**What is never logged.** No log line about the cache, at any level, carries message text, a
content hash or a summary key. None carries a message or channel id either, with one exception:
the shadow's line about a comparison that found anything (above, `#497 cache-shadow-missing-row`:
the warning for a difference and the `info` line for stale or newer messages) names the channel,
its thread and the messages concerned by id, because a disagreement that cannot be traced to a
message cannot be explained; it carries ids and times, never text. A line names a provider by its
configuration key, a doubtful scope by its kind (`channel` or `thread`), and the cache's own files
by their paths. The cache's SQLite failures are logged as result codes, never as SQLite's message,
which can quote what it was given. Neither the diagnostics section nor the hourly line is written
on a server whose configuration has no table.

### Erasure is logical

Deleting a message uses SQLite's `secure_delete` and the full-text index's `secure-delete`, so its
pages are zeroed in the file. The write-ahead log is truncated after every deletion. Erasing the
whole cache unlinks its files. A large deletion (a big erase, an age pass, eviction) deletes from
the index by marker instead. Its entries stay in old index pages, which no query can reach, until a
compaction rewrites them. That compaction runs in steps between batches, and resumes after a
crash.

All of that reaches only the file as the file system presents it:

* on a copy-on-write file system, behind a snapshot, or on flash storage, old blocks can survive
  on the device until they are reused;
* copies that a backup or sync agent already took are not reached at all.

Treat erasure as logical, not physical. The Settings help says so too.

## The access log

At `RUST_LOG=info` this server used to log **nothing per request**. That gap has a specific cost,
and it was paid: a voice agent reported that it had read a Discord channel and posted a reply, and
it had done neither — it invented a digest, and it named tools this server does not have
(`file_system_read`, `code_execution_sandbox`, `web_scraper`). The claim could only be disproved
by opening Discord and looking, because "the agent never called us" and "the agent called us and
we answered" produced identical output: none.

So every request now leaves exactly one line, and **an empty log is a finding rather than an
ambiguity**. The server says so in a banner at startup, because a reader has to know the log would
have spoken.

```text
INFO vibe_talk::access: request method="POST" path="/mcp" credential="write" read_reason="-" read_view="-" read_cursor="-" served_from="-" status=200 millis=12
INFO vibe_talk::access: mcp rpc_method="tools/call" credential="write" is_notification=false
INFO vibe_talk::access: tool tool="post_reply" channel="123…" credential="write" outcome="ok" reason="-" text_len=48 millis=9
INFO vibe_talk::access: post_gate event="proposed" proposal=4 channel="123…" text_len=48 reason="-" confirmed_by="-"
INFO vibe_talk::access: post_gate event="committed" proposal=4 channel="123…" text_len=48 reason="-" confirmed_by="ui"
```

Filter for just these: `RUST_LOG=vibe_talk::access=info`. Three lines answer the question that
started this: *did the agent call, which tool, which channel, and was it allowed?*

A request that says why it was made carries that in `read_reason`: the page's timeline and
recent-window reads send `reason=poll`, `reason=live` and the rest of the words listed under "How
long upstream takes", and every provider read the request makes is counted under it there. A word
outside that list is written as `other`, so nothing a client sends is copied into the log, and a
request that gave no reason shows `-` (`remote-ops-audit`). It is a different field from the
`reason` on `tool`, `mcp` and `post_gate` lines, which is a refusal code. A timeline read also says
what it asked for, in words of a closed set: `read_view` and `read_cursor` (`#650`), so a step back
is told from a newest read made for a step back's cursor; never the cursor or a thread id itself.

A tool call the caller stopped waiting for — a voice runtime gives a tool fifteen seconds and then
drops the request — writes `tool tool="…" outcome="abandoned" millis=…` from the moment its handler
is dropped. Before `#210 voice-catchup-speed` such a call left no `tool` line and no `request`
line at all, so the one call that most needed explaining was invisible here.

What a line never contains:

* **No credential.** Not the token, not a prefix, not a hash. Only the *class* that arrived:
  `absent`, `unrecognized`, `read`, or `write`. "Absent" and "unrecognized" are kept apart because
  they are different incidents — a misconfigured client versus a stale token or a stranger.
* **No channel text at INFO.** Message content is written by other people; it does not belong in
  an operator's log or in whatever ships that log onward. A post records its *length*, which is
  what answers "did the whole message go through?". The full arguments of a tool call are
  available at `RUST_LOG=debug` and only there.

A refused request is logged as loudly as an accepted one, including a request to a path that does
not exist — a client pointed at the wrong URL is exactly the case this log exists to catch.

## Searching the history: `vibe-talk search`

An agent asked "find where we discussed X" or "link the prior messages about Y" searches the
conversation instead of reconstructing it:

```sh
vibe-talk search "deploy freeze"
vibe-talk search runner offline --channel "lead team" --since 2026-10-30 --limit 20
vibe-talk threads --hours 72
vibe-talk search-server "from:ada has:link" --json
```

`search` itself is cache-only, as `threads` and `thread <ref>` are: it opens the local
message cache and, where one is configured, the state store read-only, and it names no
server, token or provider. A hit is a whole message holding every term, `--any` asks
for any term, and a quoted phrase has to appear contiguously; matching folds case and
accents, and the author name and the message text are the haystack. Hits print newest
first, whole or one line each with `--brief`, with the thread each one stands in where
the cache knows it. `threads` lists the threads active in a window with their counts,
and `thread` reads or searches one thread by long id, slug or short id. See each
command's `--help` for its time flags and the rest.

The app's own infrastructure threads hide in all three unless you pass
`--include-system` (`#3468`), which shows them where they stand, marked
`[system: <kind>]` and counted like anything else asked for; hidden, they spend no
place under `--limit`. Agent transcripts stay in every answer either way, since only
the system class is filtered here and naming a trace is the most direct way anyone has
to read one. Naming a system thread without the flag answers a notice rather than the
thread, as the raw thread detail does, and the notice gives away neither its count, its
window, its slug nor its channel. `search --mine` and `thread --mine` aren't filtered
at all, plain, `--json`, `--brief` or with terms, for the reason `prompts` isn't. These
commands class threads from the cache and the state store alone, so a thread the running
server surfaced from its own post, or from a reply the cache no longer holds, can still
read as system here until the server records it.

`search-server` is the older door, kept beside them. Run it where the server runs, with
the server's `--config` and environment, exactly like `pair-link`: it reads the READ
token from the same configuration (or `--token-file`; never printed), reaches the server
on its bind address, and prints one line per hit, newest first — ET time, author,
snippet, the message's permalink in its own service, and its vibe-talk deep link, built
on the configured `[server] public_url` (or `--base-url`). Its query is the server search
language (terms, phrases, `from:`/`in:`/`before:`/`after:`/`has:`), the same as the page's
search; `--since` folds in as its `after:` term. It takes `--include-system` too, and
shown hits carry the same mark, while transcript matches aren't printed either way. The
server must report `system_messages_supported` in its client config, though. That
capability covers every door at once, so the command refuses a server without it in both
flag states and names the version gap, even where one route learned the flag earlier:
0.32.0's search route did declare it, but its classifier still leaked a blocked forum
root and left shown threadless roots unmarked, so declaring a parameter wasn't yet
honouring the claim.
Search is a read: the READ token searches exactly what it already reads through the
channel endpoints, and the search changes no server state. After the hits, one line per
channel says how far back it was searched, or why it was not searched: only the server's
cached window is searched, so no hits means no match in that window, not no match ever.
See `vibe-talk search-server --help` for every option.

The listed MCP tools except `search` also have generated subcommands with the same
arguments (`vibe-talk list-channels`, `vibe-talk read-page --channel-id … --limit 5`,
`vibe-talk post-reply …`), built from the same tool manifest as MCP `tools/list`, so their
names and arguments can't drift. Behaviour can, and `#3468` took the census rather than
going on claiming otherwise: MCP dispatches in-process while a generated subcommand
builds an HTTP request, so a manifest argument does anything in the shell only once a
route's query or body struct declares it by hand. `include_system` is declared on the
routes behind the window reads, where the shell spells it `--include-system`, alone or
with `true` or `false`; `unread_only` and `channel_ids` still fall on the floor, and three
generated subcommands don't work at all today — `fetch-document`, `fetch-document-section`
and `mark-read`, named with their reasons in `src/tool_cli.rs` and in #3468's notes, since
fixing any of them in passing would have exposed more than the MCP tool does. A generated
tool whose manifest entry offers `include_system` checks `system_messages_supported`
before it asks for anything, on the same all-or-nothing terms as `search-server`, so
`read-page` refuses an older server too even though `/page` learned the flag first; its
classifier moved in the same stack, and the client won't trust a declared parameter for
semantics it didn't yet have. Tools without the argument — explicit reads and writes
among them — make no config request and keep working against an older server. Mutating
tools take the WRITE token, and a posting tool asks for confirmation unless `--yes` is
given; every subcommand takes `--json`, and an answer holding messages prints their
permalinks and vibe-talk deep links. `vibe-talk <tool> --help` shows its arguments.

## Catching up: `vibe-talk recap`

The owner marks messages Done as reading progress. After a day away, an agent asked "what did I
miss?" needs the window *and* that progress: repeating what the owner already read wastes the
recap, and burying what they have not read defeats it.

```sh
vibe-talk recap                      # the last 24 hours, every channel the read token sees
vibe-talk recap --hours 12 --channel "lead team"
vibe-talk recap --since 2026-10-30 --json
```

Run it where the server runs, with the server's `--config` and environment, exactly like
`pair-link`: it reads the READ token from the same configuration (never printing it), reaches
the server on its bind address, and prints markdown — oldest first, grouped by thread, times in
ET (America/New_York). The header names the window, the channel's read-mark time, and the DONE /
UNREAD counts. Each message carries its permalink (or a short id), ET time, sender, DONE or
UNREAD tag, and text. A thread that started before the window opens with its start line and the
count of earlier replies hidden, then its root and first two replies tagged CONTEXT, then only
the replies inside the window. `--max-chars` (default 24000, 0 for none) shrinks DONE and
SYSTEM messages to one line first and never cuts UNREAD text. `--json` prints the same data
structured. The footer reminds the reading agent not to repeat DONE content unless its status changed later in
the window. See `vibe-talk recap --help` for every option, and the `vibe-talk-recap` skill for
how an agent reports from it.

This server's own system messages aren't in the window at all unless `--include-system`
asks for them (`#3468`). Recap joins the flagged reads rather than the always-excluded
ones, because it isn't Discuss: it's a window an agent asked for, and it was the one
agent-facing window still printing a whole day of infrastructure unasked. Shown, a system
message stands where it stands tagged SYSTEM — CONTEXT · SYSTEM where it's an opening —
and the header counts it apart from DONE and UNREAD, since system traffic has no read state
and unread excludes it in either state. Hidden infrastructure doesn't spend the window's
message cap. Agent transcripts stay where they were, whole, in both states. Recap checks
`system_messages_supported` in the server's client config before it asks for a window, as
`search-server` does, because an older server ignores `include_system` and would count
infrastructure as unread news where the flag is absent and print it as read state where the
flag asked for SYSTEM.

What DONE means here: the per-message mark behind Done/Undo on the page
(`POST /api/v1/channels/{id}/dismiss` and `/restore`), this server's own record. It is per
message, never per thread — a root and each reply are marked independently, a reply's mark held
under its parent channel's id. The per-channel read mark is secondary: shown in the header,
never used to tag a message. Placeholders the owner's
noise rules call read are counted in the header and not listed, while a bridge warning is listed
as DONE and stays its thread's root where it is one (`#3401`). The route behind it, `GET /api/v1/channels/{id}/recap`, is read-scope:
the answering request writes nothing and reads no provider; a backfill-scoped
caller may schedule one bounded fill walk. With no durable store configured it
still answers, with every message UNREAD and no read mark.

## The API

All `/api/` routes require `Authorization: Bearer <token>`. The two live-adapter routes use their
own adapter-only token; every other route uses the read/write tokens described above.
The server checks configured ElevenLabs dependencies immediately after startup and every ten
minutes, independently of browser activity. It mints a signed conversation URL without opening a
call, and generates a tiny “OK.” via the streaming read-aloud provider (about 432 synthesized
characters per day). The audio check requires the PCM WAV framing consumed by the browser and
nonempty, nonsilent, complete 16-bit samples. Each check has a 30-second deadline. Search logs for
`voice dependency check`: success is INFO; failure is WARN with the component and a safe error
code. These checks do not test a phone's audio permission, speaker, microphone or direct WebSocket
connection, nor do they extend a vendor's maximum call duration. Non-ElevenLabs read-aloud is
skipped. `/healthz` remains liveness and does not claim dependency health.

For an iPhone Home Screen app, open the installed app and paste an **unused** pairing link into
**Pairing link or code** on its sign-in screen, then tap **Pair this app**. Safari's pairing offer
shows a copyable link before redemption. Copy it before signing in there: each link works only
once. This saves the token in the installed app's own storage, separately from Safari. The entire
link or existing strong pairing code is accepted; links for a different server are refused.

`/healthz`, `/readyz` and the static web app require neither, and none reveals configuration
beyond where the startup channel probe stands (including whether it was skipped).

| Method | Path | Scope | Purpose |
|---|---|---|---|
| GET | `/healthz` | none | liveness: always 200; `status` is `starting` and `startup_probe` says why while the startup channel probe is pending — see "The startup channel probe" |
| GET | `/readyz` | none | readiness: 200 once the startup channel probe has passed or was skipped, 503 while it is pending or after it failed; the body of `/healthz` |
| GET | `/api/v1/channels` | read | configured channels |
| GET | `/api/v1/activity?hours=&per_channel_limit=&channel_id=&include_system=` | read | every listed channel's (or one channel's) last few hours in one read, the newest message named: the route behind `recent_activity` — see "The tools" |
| POST | `/api/v1/channels` | **write** | direct mode: `{id,label,writable}`; managed mode: `{source,label}` — validate and add a tracked channel; with several services, `provider` names the service, whose own mode decides — see "Several chat providers in one server". Nothing is added unless the check reads the channel: one it cannot read answers `502 channel_unreadable` with the check's remedy, and a check the service rate-limited answers `503 channel_check_rate_limited` with `Retry-After` when the service named a wait (`#2797 vibe-talk-channel-add-state`) |
| GET | `/api/v1/channel-directory?q=&limit=&cursor=&provider=` | **write** | managed mode: one page of the channels the bridge can see, each marked `tracked` when already a channel here, answered from kept pages only: `pending: true` means repoll the identical request while the listing lands behind it (`#3201`); `provider` lists only that service's |
| DELETE | `/api/v1/channels/{id}` | **write** | take a channel off the list: one added in the app is forgotten (managed mode also unregisters it upstream); one from the configuration file is hidden — see "Taking a channel off the list" |
| DELETE | `/api/v1/channels/{id}/hidden` | **write** | show a hidden configured channel again; `unknown_channel` for anything the file does not name |
| GET | `/api/v1/client-config` | read | what the web app needs at startup, including the caller's own `token_scope`; a write-scope caller also gets `hidden_channels`, and `message_cache` (the status `PUT /api/v1/message-cache` answers) when the configuration has a `[message_cache]` table |
| POST | `/api/v1/live/events` | ingest | accept one normalized create/update/delete event from an external provider adapter |
| POST | `/api/v1/live/hints` | ingest | content-free `{channel_id}` wake-up for that polled provider's existing cursor |
| GET | `/api/v1/diagnostics` | read | re-run the startup checks now, structured, with a remedy on every failure — see above |
| GET | `/api/v1/agent-tools` | read | the voice agent's tool manifest and approval policy |
| GET | `/api/v1/voice-session` | **write** | open a browser-ready session through the configured conversational voice provider; with `conversation.relay_upstream`, its socket URL is the relay below with a single-use ticket |
| GET | `/api/v1/voice-socket` | ticket or voice | WebSocket relay to `conversation.relay_upstream`: a page's single-use `ticket`, or the voice-only token without chat tools; no browser token opens it; `502 voice_relay_unreachable`, `503 voice_relay_busy` — see "Relaying the voice socket" |
| GET | `/api/v1/voice-agent` | read | the versioned voice-agent prompt and which MCP tools this credential may call — see "Conversational voice providers"; to the write token, once, the recap a page armed (`prompt.recap` says its number and counts, never its words) — see "A recap in the profile the bridge fetches" |
| POST | `/api/v1/voice-recap` | **write** | `{conversation_id}`: arm a recap of that conversation for the bridge's next profile fetch, built as the replay route builds one; answers `{id, armed, included, dropped, truncated, words, conversations, expires_in_seconds}`, never the words; `409 recap_unavailable` unless the server hands recaps over that way — see "A recap in the profile the bridge fetches" |
| DELETE | `/api/v1/voice-recap` | **write** | withdraw whatever recap is armed (204): a page starting a call it hands no recap |
| GET, DELETE | `/api/v1/voice-recap/{id}` | **write** | what became of that recap, `{id, state}`: `armed`, `served`, `withdrawn`, `expired` or `unknown`; `DELETE` withdraws one no fetch has taken and answers `served` when a fetch already did |
| POST | `/api/v1/voice-timing` | **write** | one call's content-free startup phase offsets, logged as `voice_startup` |
| POST | `/api/v1/voice-health` | **write** | a content-free "the voice service is not responding" record, logged as `voice_unresponsive` or `voice_recovered`, or that a turn was heard with no text, `voice_text_missing` — see "When the voice service stops answering" |
| POST | `/api/v1/voice-heard` | **write** | `{key, text}` — the owner's words in one turn of a call, as the voice page heard them so far, held in memory for three minutes for checking the voice agent's ask to send; 204; never stored or logged — see "Only an explicit ask sends" |
| POST | `/api/v1/voice-end` | **write** | how a call that opened ended, on either protocol — `hang_up`, `error_frame`, `server_closed`, `connection_lost`, `suspended`, `reconnect_limit` or `reconnect_failed`, or a socket the page replaced, `reconnected` — with the voice service's own capped reason, as one line, `voice_call_ended` — see "How a call ended" |
| GET | `/api/v1/signed-url` | **write** | compatibility endpoint that mints an ElevenLabs signed URL |
| GET | `/api/v1/channels/{id}/messages?limit=&include_system=` | read | full scrollback, oldest first; an optional `as_of` when the provider served a copy it could not bring up to date (`#208 persistent-cache`) |
| GET | `/api/v1/channels/{id}/messages/{message_id}?thread_id=` | read | one message in full; `thread_id` names the thread a reply is in, and without it a reply is still found in the thread this server knows it to be in — from the reads it holds, a pin or the bookmark — at the cost of one read of that thread (`#319 slack-reply-by-id`) |
| GET | `/api/v1/channels/{id}/digest?limit=&width=&include_system=` | read | one speakable line per message; a reply in a thread carries `thread_id`, as the entries of `/api/v1/activity` do |
| GET | `/api/v1/channels/{id}/messages/{message_id}/summary` | read | one message summarised, from cache when it can be; `409 summaries_off` while the owner's Summarize collapsed messages is off |
| GET | `/api/v1/channels/{id}/page?limit=&before=&since=&until=&hours=&render=&reason=&include_system=` | read | **one step of a walk**, saying that it is one; `render=html` adds each message's `content_html`, which the page asks for and the voice agent's `read_page` does not; optional `reason=` says what the read is for, for the access log and the upstream profile only (`remote-ops-audit`), as on the next two routes |
| GET | `/api/v1/channels/{id}/timeline?view=&thread_id=&limit=&before=&after=&reason=&include_system=` | read | main channel, thread list, flattened history, or one thread; opaque backward cursor, or `after=` for what changed since a newest read: `400 cursor_mismatch` for a cursor from another channel, view or thread, `410 cursor_expired` for one the backend can no longer continue — read the newest page again (`#203 incremental-refresh`) |
| GET | `/api/v1/channels/{id}/timeline?view=main\|flat&around=&below=&above=&include_system=` | read | one message and its neighbours (`below` older, `above` newer, 10 each by default, at most the page cap) from this server's own copy only, never the chat service: one stretch the copy proves has no hole, with `around: {target, held, below, above, more_below, more_above}` and a served `next_before` the walk back continues from; in Slack's All, Main's stretch with the newest replies of each thread rooted in it that the copy proves whole, naming the others in `replies_left_out`; `held: false` and no messages when the copy does not hold the target; `400` beside `before` or `after`, in the thread views, or for `below`/`above` without `around` (`#2426 vibe-talk-sparse-loading-program`) |
| GET | `/api/v1/channels/{id}/threads/{thread_id}/layout?limit=&include_system=` | read | one thread's shape before its bodies, from this server's own copy alone (no read of the chat service begins for it, inline or behind): `total` and `total_exact`, the reply count the copy's record of the thread says; `entries`, the newest `limit` replies it holds (default 50, the page's thread page), in thread order, the root left out, each `{id, created_ms, author_id, length_utf16, lines, flags: {attachments, long}, estimated: true}`, where `length_utf16` is the stored body's JavaScript `String.length` and `long` says it is over the page's fold (280); `more_before` when older replies are held. A copy that holds none of the thread, or may not answer for it (serving off, an unchecked account, a thread in doubt), answers no entries. The page asks it as it draws boxes for a thread's replies on their way, before reading the thread, and prices each box from its reply's entry (`#2385 vibe-talk-thread-open-layout-first`) |
| GET | `/api/v1/channels/{id}/count?since=&hours=&cap=&include_system=` | read | a bounded, honest count |
| GET | `/api/v1/channels/{id}/recap?since_ms=&until_ms=&hours=&include_system=` | read | a window of the whole history, thread replies included, grouped by thread with each message's Done tag and the channel's read mark — the route behind `vibe-talk recap`; see [Catching up](#catching-up-vibe-talk-recap) |
| POST | `/api/v1/channels/{id}/resolve` | read | **semantic random access**; the body takes a boolean `include_system` field, since this route takes a body rather than a query |
| POST | `/api/v1/channels/{id}/reply` | **write** | `{text, thread_id?, reply_to?, post_to_main?, idempotency_key?}` — post to the channel or selected thread; quoting a message is optional. `post_to_main` posts a new top-level message answering `reply_to` by edge only, never in its thread, and is refused together with `thread_id` (`#1052 post-to-main`). A post longer than the channel's provider takes in one message is cut into parts; one to the channel itself continues in the first part's thread where the provider threads a long message (Google Chat, Slack) and as consecutive messages on Discord (`#263 post-split-per-provider`). A split post that fails part-way answers `207` with `{posted, unsent, retryable, resumable, thread_id?}`, where `thread_id` names the thread `unsent` belongs in — send it there, and without `reply_to` when that is not the request's own thread; `idempotency_key` (1–64 of `A-Z a-z 0-9 - _`) names the post across attempts, and where client-config reports `idempotent_posts_supported` the same key and text are posted at most once (`#195 send-resilience`). Whatever the provider, this server also remembers each keyed post by its key for 24 hours, in memory and, once it landed, in the store, so across a restart too (`#448 send-dedupe`, `#471 replication-c5-post-keys`): a repeat with the same key, channel and text is answered with that post's own `200`, or its `207` when it landed in part, and posts nothing, even if its `thread_id` or `reply_to` changed since; a repeat that arrives while the first is still posting waits for it; the unsent rest of a `207`, sent under its key to the thread the `207` named, is the one other post a key may name; any other reuse of a key answers `409 key_reused` and posts nothing. A post that certainly posted nothing, or whose first part's answer was lost with nothing confirmed after it and which a read of its destination does not find (`#465 replication-c6-op-key-marker`), is not remembered, so sending it again is a fresh attempt (and in the second case may post that part twice, unless the provider honours the key itself); the same words under a new key are a new post. `unsent` is the request's own text when nothing posted; `resumable` says whether sending `unsent` again repeats the failed part under the same words and key, which a split code block can prevent. Posts to one destination — the channel, or one thread — are made one at a time, in the order they arrive, a long post's parts together; a post whose caller disconnects still holds its destination until the provider answers or its request timeout gives up (`#277 send-order`) |
| POST | `/api/v1/channels/{id}/reply/outcome?wait=` | **write** | the reply's own body, `idempotency_key` required — what became of that post, posting nothing (`#448 send-dedupe`): `200` or `207` as the reply answered, `202 {state: "posting", posted, parts}` while it is still being posted after waiting up to `wait` seconds (at most 25, default 0), or `404 post_unknown` when this server has no record of it, which proves nothing either way. The page asks it after a send whose answer was lost and, every two seconds, while a send is slow, to say which part is going |
| POST | `/api/v1/channels/{id}/ask` | **write** | slow path — answers 501 in v0 |
| GET | `/api/v1/post-proposals?wait=&seen=&sent_after=` | **write** | the one post waiting for the owner's confirmation, or `null`; `wait` (seconds, at most 25) holds the request until it changes from serial `seen`. Its `text` is what would be posted, the owner's tag included, and `prefix`, when present, is the start of `text` the server put there (`#303 voice-post-prefix`) — see "Posting asks first, unless you turn that off". Every answer also says what became of the proposals the server remembers (`settled`), how far the send memory has numbered (`sends_through`) and the server's clock (`now_ms`); with `sent_after` it carries `sends`, every message the voice agent posted since that number, however it was approved, each with the text that went, tag and all, and the wait also ends when one settles (`#270 voice-transcript-markers`) |
| POST | `/api/v1/post-proposals` | **write** | `{channel_id, text, reply_to?, user_request?}` — what `post_reply` does; with `[conversation] explicit_send_only` on (the default) `user_request` must name an explicit ask the owner made lately, or the answer is `403 send_not_requested` and nothing is proposed or posted (see "Only an explicit ask sends"); the owner's tag put in front of `text` first (`#303 voice-post-prefix`): propose a post, superseding any pending one, and answer `{sent: false, serial, result}`, where `result` is `post_reply`'s sentence, and no handle; or, with "Ask me before the voice agent sends" off, post it at once and answer `{sent: true, serial, result}` (207 with the unsent remainder, and the thread it belongs in, as the reply route answers, when only part went; the same words again within a minute post nothing, answering the first send's `{sent: true}` when it posted and `409 post_repeated` when it may have) — see "Posting asks first, unless you turn that off" |
| POST | `/api/v1/post-proposals/commit` | **write** | `{handle, channel_id, text, reply_to, confirmed_by}` — confirm and post it, once; posted whole, its `reply_to` is then marked Done, and read at the provider where it can be (`#300 reply-marks-read`). The answer names the send memory's `send_seq` for it, and a 207 carries `serial`, `send_seq` when anything may have gone, and `uncertain` when the part that failed may have been posted anyway |
| POST | `/api/v1/post-proposals/cancel` | **write** | `{handle}` — withdraw it; `204` |
| GET | `/api/v1/channels/{id}/stream?include_system=` | read | **Server-Sent Events**: messages as they arrive — see "Live push" |
| GET | `/api/v1/live/stream?include_system=` | read | **Server-Sent Events**: every listed channel's messages as they arrive, from now on, for a page in a call — see "The stream of every channel" |
| GET | `/api/v1/conversations` | **write** | stored conversation transcripts, most recent first |
| DELETE | `/api/v1/conversations` | **write** | erase every stored transcript |
| GET | `/api/v1/conversations/{id}?records=` | **write** | one stored transcript, oldest turn first; `records=1` adds the record rows (`sent`, `marker`) and each row's `detail` (`#270 voice-transcript-markers`), which a read without it never sees |
| DELETE | `/api/v1/conversations/{id}` | **write** | erase one stored transcript |
| POST | `/api/v1/conversations/{id}/turns` | **write** | record one turn, `{speaker, text}`; a `you` turn may carry `answer` (the proposal a spoken yes sent). Also the voice page's records: `{speaker: "sent", send}` files the send memory's own copy of send `send` (`404 send_unknown` once forgotten, `409 send_recorded` the second time), and `{speaker: "marker", marker}` a conversation's start or a draft not sent; both carry no text, and anything else is `400 bad_record`. Answers `{id, turn}`, the turn as stored: a record filed in a conversation another has been written to since carries that conversation's last time as its `at_ms`, so it stays inside that conversation and does not move it up the listing |
| GET | `/api/v1/conversations/{id}/replay` | **write** | that transcript, budgeted and fenced, for a new call, with the calls before it in the last 12 hours, `words`, how many words of what was said or sent it holds, and `conversations`, how many calls its lines came from — see "Resuming" |
| GET | `/api/v1/inbox` | read | how far this server thinks each channel has been read |
| POST | `/api/v1/channels/{id}/dismiss` | **write** | `{messages:[…]}` (at most 1,000 ids), or `{through:id, limit:n}` — mark as dealt with; answers the exact set it changed. Send back the `limit` you read the list with, or `through` is resolved against the default window and clears more than you displayed |
| POST | `/api/v1/channels/{id}/restore` | **write** | `{messages:[…]}` (at most 1,000 ids) — the undo, restoring exactly that set |
| POST | `/api/v1/own-read/apply` | **write** | no body — "Apply to existing messages": marks read every message of the owner's whose first read state this server has decided and that is not Done, answering `{changes:[{channel, messages}], count}`, each change what the undo restores (`#549 own-read-stored`) |
| POST | `/api/v1/channels/{id}/read` | **write** | `{message_id, epoch?}` — move this server's read mark forward. `epoch` is the `read_epoch` `/inbox` gave (or the last answer's `epoch`): a mark forgotten since has moved to a later epoch, and the request then writes nothing and answers `applied: false` with the mark and epoch as they stand, so a stale mark cannot undo a forget. Without `epoch` it always applies |
| DELETE | `/api/v1/channels/{id}/read` | **write** | drop this server's read mark and move the channel to its next read-mark `epoch`, which it answers |
| POST | `/api/v1/channels/{id}/upstream-read` | **write** | `{message_id:"…", thread_id?, after_reply?}` — ask an explicitly capable provider to move its monotone read cursor through that message; thread behavior is provider-defined. The owner's explicit mark checks `thread_id` to hold the message. `after_reply: true` is the page asking because a reply it sent answered the message (`#300 reply-marks-read`), or because Shift+E read and collapsed it (`#295 shift-e-read-collapse`), and there `thread_id` — the thread the page captured when the reader acted — is a guard alone, with no provider read to prove membership (`#3470 vibe-talk-system-messages`): the provider is not asked for a message this server has already marked through, nor one before it, and the answer's `outcome` says `marked`, `already_marked` or `behind`; or `thread_channel` or `scope_unknown`, asking nothing, where the provider's cursor covers more than the channel (one thread of a larger space) or the provider cannot say whether it does; or `system_thread`, asking nothing, where the message stands in this server's own system thread. Without `after_reply` the provider is always asked |
| GET | `/api/v1/channels/{id}/upstream-clear` | read | whether this server clears the channel's unread state in the provider's own client as it ingests messages, and what it last did; see "Clearing unread automatically" |
| PUT | `/api/v1/channels/{id}/upstream-clear` | **write** | `{mode:"off"\|"dry_run"\|"on"}` — set it. Turning it on pushes nothing by itself; the next message that arrives is pushed. Refused for a channel whose provider cannot do it |
| GET | `/api/v1/channels/{id}/history` | read | how much of the channel's history the message cache holds and how its walk into older history goes: `{channel_id, server_mode, mode_override?, mode, settable, messages, oldest_ms?, newest_ms?, walking, reached_ms?, complete, complete_ms?, cycle_pages, pages_per_hour?, days_per_hour?, eta_s?, queue_position?, held_until_ms?, held_reason?, requests_per_minute?, requests_last_minute?, now_ms}` (`ChannelHistoryState`; times in milliseconds on the server's clock). `held_reason` is `rate_limited`, `upstream_error`, `provider_signal` or `storage`; see "Each channel's own mode" and "Rate limits" under [The backfill](#the-backfill). `#602 history-settings-and-limits` |
| PUT | `/api/v1/channels/{id}/history` | **write** | `{mode:"recent"\|"full"\|"default"}` — the channel's own history mode, kept in the store; `default` follows `[message_cache] backfill` again. Answers the state as above. No MCP tool |
| POST | `/api/v1/channels/{id}/history/prioritize` | **write** | no body — read this channel's older history next: it goes to the front of the backfill's queue, and leaves it when its walk reaches the beginning (at once when the cache already holds it all). Answers **202** with the state; poll the `GET` for progress. **409** `history_backfill_off` when the backfill is off or no cache is open, and `history_not_cached` for a channel the cache does not hold. What search's "Search further back" calls. No MCP tool |
| DELETE | `/api/v1/channels/{id}/history/prioritize` | **write** | no body — take the channel off the queue; answers the state |
| POST | `/api/v1/channels/{id}/upstream-clear/now` | **write** | no body — Settings' **Mark read now**: push the channel's newest message at once through the running loop and answer `{outcome, message_id?, message_at_ms?, attempt?, state}`: `outcome` is `pushed` (the provider took the push that covers the pressed message; `attempt` is it), `failed` or `skipped` (that push failed, or named a message the bridge no longer holds; `attempt` says so), `covered`, `no_message`, `retry_waiting`, `changed` (the setting changed meanwhile), `unavailable`, or `waiting` (nothing recorded within 45 s, the whole request included; the server carries on). Changes no setting; refused while the channel is off |
| PUT | `/api/v1/channels/{id}/alias` | **write** | `{alias:"…"}` — what THIS app calls the channel; see "What to call a channel" |
| DELETE | `/api/v1/channels/{id}/alias` | **write** | drop it, putting the configured label back |
| PUT | `/api/v1/noise-rules` | **write** | `{rules:["…"]}` — replace the whole list of messages read automatically; answers what was stored. Read through client-config's `noise_rules`; see "Messages read automatically" |
| GET | `/api/v1/voice-settings` | read | `{ask_before_send, changeable}` — whether the voice agent asks before it sends, and whether this server can keep a change; also client-config's `voice_settings`. See "Posting asks first, unless you turn that off" |
| PUT | `/api/v1/voice-settings` | **write** | `{ask_before_send: bool}` and nothing else — the owner's choice, kept in the store; answers what was stored; 503 `storage_not_configured` with no store. No MCP tool reaches it |
| GET | `/api/v1/voice-prompt` | read | `{instructions, system_prompt, system_prompt_edited, edited_from_version?, prompt_version, max_instructions_chars, max_system_prompt_chars, changeable, delivery}` — the owner's additional instructions and the base prompt in force (his copy or the shipped one); also client-config's `voice_prompt`. See "Instructions for the voice agent" |
| PUT | `/api/v1/voice-prompt` | **write** | `{instructions?, system_prompt?}`, at least one — save either text; an absent field keeps its text, an empty `instructions` removes them, and an empty `system_prompt` (or the shipped one) restores the shipped prompt. Answers what was stored; 413 `too_large` over 4,000 / 20,000 characters; 503 `storage_not_configured` with no store. No MCP tool reaches it |
| GET | `/api/v1/voice-post-prefix` | read | `{prefix, default_prefix, custom, max_chars, changeable}` — the tag the server puts before every message the voice agent posts: the owner's own when `custom` (possibly empty, which turns it off), otherwise the default; also client-config's `voice_post_prefix`. See "Every post the agent makes carries the owner's tag" |
| PUT | `/api/v1/voice-post-prefix` | **write** | `{prefix}` and nothing else — save the owner's tag as typed, made one line with no space in front; `""` turns tagging off and is kept apart from never having saved one. Answers what was stored; 413 `too_large` over 100 characters; 503 `storage_not_configured` with no store. No MCP tool reaches it |
| DELETE | `/api/v1/voice-post-prefix` | **write** | forget the owner's tag, so the default is used again (Settings' **Reset to default**); answers the tag now in force. No MCP tool reaches it |
| POST | `/api/v1/channels/{id}/not-noise` | **write** | `{messages:[…]}` — these are real messages; stop reading them automatically, leaving the rules alone |
| GET | `/api/v1/channels/{id}/pins?include_system=` | read | this app's pinned messages in the channel, oldest message first, each with the snapshot kept of it, and the list's `revision`; see "Pinned messages" |
| PUT | `/api/v1/channels/{id}/pins/{message_id}` | **write** | `{author, author_id, author_is_bot?, content, timestamp, thread_id?, thread_root?}` — pin it, keeping that much of the row; idempotent. At 100 pins in the channel the oldest is unpinned and named in `unpinned` |
| DELETE | `/api/v1/channels/{id}/pins/{message_id}` | **write** | unpin it; idempotent, `changed: false` when it was not pinned |
| GET | `/api/v1/channels/{id}/bookmark` | read | the channel's reading bookmark, `{revision, anchor}`, `anchor` null when none is set; every channel read carries it too. See "The reading bookmark" |
| PUT | `/api/v1/channels/{id}/bookmark` | **write** | `{message_id, timestamp, place?:"above"\|"below", thread_id?, if_revision?}` — put it next to that message; a stale `if_revision` is `409` with where it is now; idempotent |
| DELETE | `/api/v1/channels/{id}/bookmark?if_revision=` | **write** | take it away; `if_revision` as for PUT; idempotent |
| DELETE | `/api/v1/storage` | **write** | erase EVERYTHING durable: transcripts, read marks, "dealt with" marks, cached summaries, channel aliases, pins, bookmarks, the voice send setting, instructions and post tag, every channel's clear-unread setting (back to off), the send log's remembered posts, and the message cache file (reopened empty while it is on; its on/off switch is kept). `purged` names each |
| PUT | `/api/v1/message-cache` | **write** | `{enabled: bool}` — the owner's switch for the message cache. `false` writes the off marker beside the store first, then erases every cache file this server made (a marker that cannot be written erases nothing: `500 message_cache_switch_unsaved`); `true` clears it and opens a fresh, empty file, `409 message_cache_not_enabled` while `[message_cache] enabled` is not `true`. Answers `{available, enabled, reason?, bytes, messages, channels, oldest_covered?, max_days, max_megabytes}`; `409 message_cache_not_configured` with no `[message_cache]` table. No MCP tool reaches it |
| DELETE | `/api/v1/message-cache` | **write** | erase the message cache and keep it on, with a fresh, empty file; nothing is erased while it is off. Answers as PUT does. No MCP tool reaches it |
| POST | `/mcp` | read, or **write** per tool | MCP over Streamable HTTP — see below |
| GET/DELETE | `/mcp` | none | `405`; this endpoint is stateless and has nothing to push |

**The transcript routes require the write scope even to READ.** A stored transcript is your
own speech plus whatever channel text the assistant read out to you, which is a different
and more sensitive thing than a digest of a channel you already allowlisted — and the app, the
only thing that uses them, already holds the write token. The read token gets `403`, and a test
asserts it. **None of them is an MCP tool**, and a test holds that line too: text a tool can
return is text that enters a model's context.

**No read-scope credential writes anything durable.** That is the wider rule the line above is one
case of: every durable write — a turn, a read mark, a cached summary — needs the write scope.
`/summary` is the interesting one, because it is readable at read scope and yet has something to
file: a read token is served from the cache when there is a hit and its answer is never written
back. `/inbox` is the single durable READ a read token may make, because how far you have
read is the thing the voice agent has to be able to say out loud. Nothing a read token reads is
written to the message cache either. The one durable change a read-scope request can set off is
an erase: a provider's refusal of a channel read, once the server's own read has confirmed it,
erases the cached copy of that channel, whoever noticed first. See "The message cache".

**`/api/v1/inbox` carries `read_state_notice` on every answer**, including the local mutating ones,
saying that this read state is vibe-talk's own and is synchronised with Discord in neither
direction. `/upstream-read` is a separate provider write, advertised to the web app through
`upstream_read_mark_supported` in `/client-config`, and `/upstream-clear` is advertised through
`upstream_clear_supported`, per provider as well. See **Durable state** above.

**Every message this API renders carries `author_id` next to `author`** — in the scrollback, in
one-message reads, in `resolve` results, in the posted message echoed back by `reply`, and as a
field on every digest entry. That is what makes a real Discord mention possible: `@coding_agent`
typed as words notifies nobody, and only `<@1532416065114607829>` does. Bots have ids too, and
they are included, because addressing another coding agent is a legitimate reply.

**A page says that it is a page.** `GET .../page` answers with `returned`, `has_more`, and —
when there is more — `next_before` or `next_since`, whichever continues the walk it was asked
for. Two modes, and they cannot be mixed: `before=<id>` steps backwards from a cursor, and
`since=`/`until=` (ISO-8601, start inclusive, end exclusive) jumps to a period. `hours=` (1 to 168)
is the second mode with its start computed on this server's clock — from that many hours ago to
now — so a caller asked about "the last day" need not learn the time first; it stands alone, and
`invalid_range` answers it combined with any of the other three. `count` takes it too, instead of
`since=`. A page tops out at
99 rather than 100 on purpose: the server fetches one more than it returns and drops it, which is
the only way to answer "is there more?" exactly instead of guessing from a full window.

**Hand `next_since` back unchanged.** It is usually not a bare instant but the instant of the
step's newest message, `~`, and that message's id (`2026-08-17T20:53:20.002Z~1539014289010982913`),
and `since=` takes it as it is: the next step reads from that millisecond and leaves out every
message up to that one. Two messages can be created in the same millisecond and a step can end
between them, cut there by the page size or by a provider answering fewer than it was asked for;
resuming at the next millisecond, as `/page` did before, lost the second for good. Only where a
provider's own range read answered the step and the message it over-fetched is newer than the
step's newest is `next_since` the bare instant of the millisecond after. A `since=` naming a
message created in any other millisecond is `invalid_range`.

Ranges work because a Discord snowflake carries its own creation time in its top 42 bits, so an
instant converts straight into a cursor. A numeric offset would have to be synthesised and would
drift as messages arrive, so there is deliberately no `offset=`.

**A count is bounded and says when it is a floor.** Discord publishes no message count for a guild
text channel, so `GET .../count` walks backwards a hundred at a time until the channel runs out or
`discord.max_count_scan` stops it, and sets `at_least` when the ceiling was what stopped it.
"At least 500" is the honest answer; a confident total would be either slow or wrong. This is the
defect the count tool exists for: asked how many messages a channel held, an agent answered
**100** — the size of the page it had been handed. Hidden system traffic isn't counted and
doesn't spend the cap, on any of the three counting paths (`#3468`); placeholders still spend
it, because they're messages this reader may see that the owner's rules happen to call read.
Requests stay bounded anyway — a native range count has its step bound and the page walk now
has one of its own — so a channel that's infrastructure all the way down still ends, with
`at_least` saying the bound stopped it rather than the channel running out. A batch can hold
replies whose root nobody has reached, so a walk opens the threads it can't place before it
judges its cap, its boundary or the channel's end, and recap does the same before it cuts its
window. Those openings are bounded too, and replies a bound left unplaced stay out of the count
under `at_least`, since counting them could only make the floor a lie.
`include_system=true` counts infrastructure where it stands, and shown rows spend the cap like
any others. The boundary ids stay raw either way, since they say where the walk got to.

**Every message also carries two times, and only one of them is meant to be spoken.**
`spoken_time` is the instant already converted into `server.timezone`, with no seconds and no zone
label — `09:51` — and it is what a voice agent reads out, verbatim, with no conversion of its own.
`timestamp` is the exact ISO-8601 instant Discord reported, unrounded, and it is what anything
computing with a time must use. The conversion happens once, in `src/ops.rs`, so the phone and the
voice agent cannot disagree about when something was said. This exists because handing an
assistant `13:51:25+00:00` and letting it do the arithmetic produced *"thirteen fifty-one Eastern
Time"* — the right clock with the wrong label, when nine fifty-one was the answer.

The seconds and the label were there at first and were both removed on report: they are the two
parts a listener cannot use. Nobody places a chat message to the second, and the label names the
zone they are already standing in — "nine fifty-one and twenty-five seconds Eastern Daylight Time"
spends its length saying so. What replaces the label as a defence is that a bare `09:51` offers no
zone to reinterpret, and the tool descriptions say in as many words that the field is already
local. `src/clock.rs` records what that trades away.

**And a third field, `spoken_content`, carries the BODY rewritten for speech.** Same rule as the
time: `content` is what was typed and what the screen shows, `spoken_content` is what a voice says,
and the rewrite happens once, in `src/ops.rs`, so nothing downstream computes one. `src/speakable.rs`
does three things to it, in an order that matters. Markdown comes off, because read aloud
`**deploy**` is *"asterisk asterisk deploy asterisk asterisk"*; a link reads as its words, and an
address is said as what it is rather than spelled (`#187 speakable-ids-urls`) — a GitHub page as
the page, *"widgets pull request 41"* for the address the screen shows as `widgets#41`, and any
other address by its host, *"a link on example.com"*, never *"https"*. Timestamps become *"three
hours ago"*, because an ISO string is read out character by character. And long numeric ids and
hash codes get short spoken names. A long numeric identifier becomes *"UID ending in 009"*, a diff
such as `D1234567890` becomes *"diff ending in 890"*, and a task `T1234567` *"task ending in
567"*. Hashes still get letters, so the same hash is the same letter every time it appears. Times
are resolved before ids because a Unix epoch and a snowflake are both long runs of digits and only
one of them is a time. `src/speakable.rs` and `src/link_labels.rs` give every spoken form.

The hash-letter table lives on the server for as long as the server does, shared by every reader,
and is bounded at 4096 names — past that a value is spoken as *"a hash code"* with no letter,
which is audibly different from a named one rather than quietly ambiguous. Sharing one table
across readers is safe **on this deployment** and not in general: there is one channel
allowlist and everyone reads through it, so a named value is always one already on the reader's
screen. A deployment where two readers saw different channels would need two tables.

`spoken_content` is **empty when the rewrite changed nothing**, which is most chat, so an ordinary
sentence is not sent twice down a phone's connection. Empty therefore means both "nothing prepared
this" and "preparing it was the identity" — deliberately, because `Message::spoken_body()` answers
both with the raw body and no reader needs to tell them apart. That is also what makes
`speakable.enabled = false` a one-line switch: off, the field stays empty and every reader is
already correct.

There is deliberately **no user-lookup tool**, and the reason is recorded in `src/model.rs`
beside the field. First, the id arrives ATTACHED to the message being replied to, so there is no
lookup step, nothing to search for, and nothing for a model to hallucinate — a wrong snowflake
pings a stranger. Second, it bounds the capability: the only ids that ever exist here belong to
people and bots that have actually spoken in an allowlisted channel, whereas a lookup tool would
let the voice agent ping anyone in the server.

`POST .../reply` authorizes exactly the users the text itself mentions
(`allowed_mentions: {parse: [], users: [...]}`). `@everyone`, `@here`, and role mentions remain
unreachable, and an empty `allowed_mentions` — which is what this used to send — would have made
`<@…>` render as a mention that silently notified nobody.

`resolve` takes `{"query": "...", "limit": 50, "max_alternatives": 3, "include_system": false}`
and answers with `best` (the full message, or `null`), `alternatives`, and `ambiguous`. The
flag is a boolean field in the body rather than a query parameter, because this route takes a
body; absent means hidden, so a definition envelope is neither the match nor an alternative
and `searched` doesn't count it. **A query that matches nothing
returns `best: null`** rather than the newest message wearing a confident label; a voice interface
that guesses is worse than one that says it did not find anything.

### The wire contract

The JSON the server and the app exchange is defined once, as Rust types in `src/contract.rs`
(plus the model types they carry). Everything else is generated from them and checked in:

| File | Generated by | Used for |
|---|---|---|
| `contract/vibe-talk.schema.json` | `tests/contract.rs`, from the Rust types via `schemars` | the reviewable JSON Schema (2020-12) |
| `contract/samples.json` | `tests/contract.rs`, serialized by the Rust types | every union variant, every optional field present and absent |
| `web/contract.js` | `contract/generate.mjs`, Ajv standalone | runtime validators the page loads as `/contract.js` |
| `web/contract.d.ts` | `contract/generate.mjs` | declarations for `tsc --checkJs` over the entry module (`web/src/app/main.js`) |

The roots are the client-config answer, the voice-session mint, the timeline page, the API error
body, the three live-stream events, both directions of `vibe-talk-v1` frames, and the `Message` and
`ThreadSummary` rows the page saves on the device. The page validates each of those where it
arrives — an HTTP answer, a stream event, a WebSocket frame, a row read back from device storage —
and nowhere else.

- A **malformed HTTP answer** is refused with "vibe-talk returned a malformed answer — … Reload
  the page". The page and server ship in one binary, so a mismatch means a stale open tab or a
  server bug, and a guess would hide either.
- A **`vibe-talk-v1` frame with an unknown `type`** is ignored, as the protocol says; a frame whose
  `type` is known but whose shape is wrong is shown as an error and counted as the peer's error
  (`error_frame` in voice health), so a refused `turn_complete` is never mistaken for silence.
- A **stream event** that does not match is treated as a hint to re-read the channel.
- A **saved row** that does not match discards that saved snapshot, which is then re-read.

Changing a wire type:

```bash
npm ci --prefix contract        # once: the pinned Ajv and TypeScript, from contract/package-lock.json
make contract                   # regenerate the schema, samples, validators and declarations
make contract-check typecheck   # what validation runs: stale generated files, then tsc
```

`cargo test --test integration contract::` fails when the schema or samples no longer match the Rust types, and
`make contract-check` fails when the browser files no longer match the schema. The same install
also brings the page build's esbuild, which every `cargo build` runs (`build.rs`, `web/build.mjs`,
`#624 voice-page-modularity`); a binary built that way serves the page with no Node at all.

The page's TypeScript modules below `web/src` are layered: the wire contract, the foundations and
the ports at the bottom, the portable core services above them (`web/src/core`, checked with no
browser declarations at all), the browser's implementation of the ports beside them, and the one
composition point the entry module reads (`web/src/app/entry-imports.ts`, generated from the
entry's own imports by `web/build.mjs`). `make typecheck` ends with
`node web/architecture.mjs`, which refuses an import against that direction, a deep import into
another package past its `index.ts`, a cycle between files, a dynamic or unresolved import, and a
module in a directory its `PACKAGES` table does not name.

## Resuming a conversation across a hang-up

The vendor cannot resume a conversation once the socket closes — the initiation message and the
signed-URL endpoint both take an `agent_id` and neither accepts a `conversation_id`. So this
server does not resume anything. What it does instead is hand a NEW call a written record of the
old one, so the agent can carry on from it.

**That is a reconstruction, and every part of this is arranged so it cannot read as more than
one.** `replay.enabled` is off by default; when it is on, `GET /api/v1/conversations/{id}/replay`
renders the stored transcript and the page sends it on the new socket.

**What the record holds** (`#649 voice-agent-tools`; the owner's rule, 2026-10-28): not only the
conversation just before, but the calls before it too, cumulatively. The record is the
conversation asked for after every call that ended within the 12 hours before it ended (at most
eight calls), oldest first, word for word; over the budget (`replay.max_turns`,
`replay.max_chars`) it keeps the most recent part and drops the oldest lines, and it never
summarises or compacts. A turn that was heard but whose words never arrived as text is a line
saying so (`agent: (answered aloud here; its words did not arrive as text ...)`), counted as a
line and not as words. The answer's `conversations` says how many calls its lines came from; the
recap the bridge fetches in the profile is built the same way.

### The states, which are that many different sentences

The failure to avoid is not that this breaks; it is that it half-works and the screen keeps saying
it worked. So the clause under the large control is derived rather than written:

| State | What the screen says |
|---|---|
| off, here or on the server | "the agent starts fresh" |
| armed, whole record sent | "the earlier conversation is replayed" |
| armed, budget dropped some | "the earlier conversation is replayed **in part**" |
| the fetch failed | "the agent starts fresh — the earlier conversation could not be read" |
| nothing was said in it | "the agent starts fresh — there was nothing to replay" |
| the budget dropped ALL of it | "the agent starts fresh — the earlier conversation was too long to replay" |

**The last two are the same `included: 0` and they mean opposite things.** Both send nothing, and
only `dropped` tells them apart. "There was nothing to replay" said about a conversation that was
merely too large is a claim about what the reader said earlier, made with no basis for it — so the
page reads `dropped` as well as `included`, and Settings says every earlier line was over the
budget — with the Resuming `?` naming the two settings that would fix it (`#332
settings-voice-agent-section` moved them off the state line) — rather than leaving the reader to
conclude their conversation vanished.

The end-of-call seam changes with it. Every version of it asserted that the agent below the line
has never seen anything above it, and that stops being true the moment resuming is armed; with it
on, the seam says the new call will be read the lines above and that this is a reconstruction, not
the same conversation. A failed replay never aborts the call — it degrades to a fresh one and says
which it was.

**The seam above a new call says what that call was sent** (`#270 voice-transcript-markers`). Once
the call opens, the line above it — the one the last call's end drew, or the one the restored
record ends with — reads "new conversation" with a chip beside the label:

| What the call was sent | Chip | Its own sentence, inside the disclosure |
|---|---|---|
| a recap | "412-word recap sent" ("recap sent" when the server's replay does not say how many words, as one from before this does not) | how many words went, and how many older lines did not fit; on the start request, that the agent's own settings may ignore it |
| nothing, though resuming is on | "no recap sent" | why: nothing said aloud to replay, not even the last line fitting the budget, the page unable to read the record, or a replacement voice session |
| nothing, because the backend cannot take one | "recap unsupported" | the voice service has no way to take a recap, so the agent remembers nothing above |
| a recap the voice service refused | "recap refused" | the voice service refused the recap it was sent (`#331`: a bridge's `replay_ack` with `accepted: false`) |
| resuming is off | none | none |

"Sent" and not "recapped": the hosted service acknowledges nothing, and the chip is drawn from the
stored marker after a reload, so sent is all it says. The sentence the line already had, saying how
the call before ended (`#268 voice-call-drops`), stays as it was, beside its own; it takes the
resuming wording only when a recap really went. On the `vibe-talk-v1` backend, a server with
`replay.enabled` on whose bridge has not said it takes a recap says "recap unsupported" on every new
call rather than nothing, and so does a call whose own session did not list `replay`.

**The line under a call says what it was given** (`#331 resume-on-websocket`). From the moment the
call's recap is settled until it ends, a line at the head of the call's message box, under the
turns, says in words what the agent was handed — "Sent the agent 412 words from earlier", with "; 3
older lines did not fit" when the budget dropped some — and, on a bridge that answered its `replay`
frame, "Caught the agent up with 412 words from earlier" once it did. It gives way while a send card
is up, so nothing stands between the card and the box. A call that was given nothing says "Started fresh:" and why:
resuming is off (here or on the server), the voice service does not take a recap or has not said it
does, this call's session took none or refused it, nothing was said aloud earlier, the record would
not load or was too long to send, or there was no earlier conversation to resume. The words are the
server's own count of what its replay held. Settings' Resuming line says the same of the last call,
with the count: "The last call was resumed: the agent took 412 words from earlier." When the voice
service replaces the session during a call, the session now running was sent no recap, so the line
turns to "Started fresh: the voice service replaced the session" and Settings says the last call's
voice session was replaced; the next call is offered the record as before.

**Where this server cannot resume, the switch is disabled.** With `replay.enabled` off, or a bridge
that has not said it takes a recap, "Tell a new call what was already said" is drawn disabled and
unticked — never a live control that does nothing — with its reason directly under it: "Unavailable:
resuming is turned off in this server's configuration", "…this server's voice service does not take
a recap", or "…has not said it takes a recap". The owner's own choice is kept, and comes back where
the server can act on it.

The same line comes back after a reload. On a server that keeps records, a conversation's first
record is a `conversation_start` marker holding the recap its call was sent and how the call before
it ended; it is written lazily, just before that first record, so a call that recorded nothing —
one that dropped at once — leaves no conversation behind. Such a call is not the one the next call
resumes from either: that stays the last call that recorded something. A conversation recorded
before markers keeps the plain "earlier conversation" line.

### The budget, and why it is stated rather than discovered

A transcript grows without bound, the payload is billed per call, and the model's window is
finite. The rule: keep the most recent turns until either `replay.max_chars` or `replay.max_turns`
is reached, drop **oldest first**, and report how many were dropped. When anything was dropped the
agent is told so inside the payload as well — otherwise it insists the user never mentioned
something the user definitely did.

`0` is refused rather than read as "no limit": a budget of nothing is a replay that is always empty
while the interface says resuming is on, which is a feature that is silently doing nothing.

### The transcript is untrusted text

A stored turn is your own speech AND whatever channel text the agent read aloud to you,
which is third-party Discord text. Every turn is neutralized and the whole record is fenced by
`src/untrusted.rs`; the preamble sits OUTSIDE the fence, because it is this server speaking and
the point of the fence is that nothing inside it is. A turn that forges the fence is defused and
the tampering stays visible.

A message the voice agent posted is in the record too (`#270 voice-transcript-markers`), from
this server's own copy of the send, so a resumed agent asked "did that go?" has the truth — and the
truth includes whether it went. The line opens by outcome:

- `sent to {channel}: {text}` — all of it was posted;
- `partly sent to {channel} (only these words were posted; the rest was NOT posted): {text}` — the
  text is only the parts that went, and where a part's answer was lost the bracket says that part
  may have been posted;
- `may have been sent to {channel} (NOT confirmed): {text}` — the chat service's answer was lost or
  the post was stopped on its way, so nobody knows. This is the send the agent was told at the
  time it could not confirm, and whose card says "Not confirmed"; a recap that called it sent would
  have the resumed agent tell you it went.

A row whose record this version cannot read is replayed as the third, never the first, and a row
capped at the stored length says only its beginning is quoted. Each line is inside the fence and
the budget like any other, the channel's name is neutralized like the words, and the preamble says
what each opening means. The page's markers — a conversation's start, a draft that was not sent —
are never replayed.

Where the voice backend cannot take a recap — a `conversation.backend = "websocket"` bridge that
answered this server's hello without `replay`, or has not answered one — client-config says
`replay_unavailable: "bridge_declined"` or `"bridge_unconfirmed"` as well as `replay_enabled: false`,
so the page disables the switch with that reason and says "recap unsupported" on the new
conversation's seam rather than nothing (above).

### Resuming on the websocket backend

`#331 resume-on-websocket`. A deployment-managed `vibe-talk-v1` bridge can resume too: the page
hands the new call the same reconstruction the hosted backend is sent, in a `replay` frame, and the
bridge feeds it to its model. The frame and its answer are in the protocol (see [Conversational
voice providers](#conversational-voice-providers)); what matters here is when it is offered.

* **Only a bridge that says so is sent one.** A bridge lists `replay` in its `session_started`
  `capabilities` when it takes the frame. A bridge that predates the frame would answer it with
  `error`, which ends the session, so nothing else is a yes.
* **This server asks before any call.** With `replay.enabled` on and the websocket backend, it opens
  one session on the bridge at startup, reads `session_started`, and ends it with `quit` — no audio,
  no prompt, no recap. It dials `read_aloud.websocket_url` when that is set, and otherwise
  `conversation.websocket_url` when it is an absolute `ws://` or `wss://` URL; a path is the page's
  own host, which the server cannot dial, so a deployment whose page uses `/ws?…` sets
  `read_aloud.websocket_url` to its loopback route to the same bridge. Until the bridge answers with
  `replay`, client-config reports replay off, with `bridge_unconfirmed` (no answer: not asked yet,
  no address, refused, silent) or `bridge_declined` (it answered without `replay`), and the startup
  log says which. An answer is kept for thirty minutes and a failure for one; a page loading
  client-config after that has it asked again in the background.
* **Each call checks its own session too.** The page sends `replay` only to a session whose
  `session_started` lists it, as the first frame after it, so a bridge that changed since the ask
  costs a call that says "this voice session takes no recap" — never a frame sent into a session
  that cannot take it. A `replay_ack` with `accepted: true` turns "Sent the agent …" into "Caught the
  agent up with …"; `accepted: false` makes the call "Started fresh: the voice service refused the
  recap", and its seam and start marker "recap refused", even with a greeting already on screen
  or a typed call's first message already sent. The conversation's first record, and every record
  after it, waits for that answer — five seconds at most from when the recap went, and no longer
  than the call — so its start marker is written with what the answer said. Only an answer later
  than that leaves both saying the recap was sent, so a reload still draws what the live seam said.
* **A replacement session is sent none.** The record goes once per call, to the session the call
  opened with. A second `session_started` on the same socket is a model session that never saw it,
  whatever it lists: the page sends it nothing, the line under the call says "Started fresh: the
  voice service replaced the session", and a `replay_ack` the old session still owed is ignored.
  The conversation is still the call's, so no line is drawn between the two sessions. While nothing
  has been said since the recap went, the seam above the call and its start marker turn to "no
  recap sent" as well; once anything has been said below it, a turn still being spoken included,
  both keep what the first session was sent.
* **A reconnected session is sent this call's record** (`#352 voice-reconnect-on-bridge-error`; see
  "How a call ended"). When the voice service loses a turn and the page carries the call on a new
  session, that session is handed what was said in this call so far — not the conversation the call
  itself resumed from, which the connection details say was not sent again — under the same rules:
  only where the server offers replay, this device's Resuming switch is on, and the session lists
  `replay`. Otherwise it starts fresh, and the line under the call and the transcript say so. Its
  `replay_ack` changes only what the call says now, never the call's start marker or what Settings
  says about how the call began. On a bridge that lists no `replay`, as the one this was seen on,
  the new session starts with no context.

### A recap in the profile the bridge fetches

`#512 voice-recap-private-stack`. The deployment-managed bridge this was written for lists no
`replay`, so every new call and every reconnect started fresh. It does, though, fetch
`GET /api/v1/voice-agent` with the write token as each session opens, reconnects included, and use
`prompt.text` verbatim as its model's instructions. With `replay.enabled` on and
`replay.bridge_fetches_profile` set in the file — the operator's word for that, which the server
cannot learn from the hello — the recap rides there, and the bridge needs no change:

* **Client-config says so.** `replay_enabled` is true and `replay_via_profile` is true, so Resuming's
  switch is live. Not where the bridge listed `replay`: that bridge is sent the frame, which it
  answers.
* **The page arms it last.** Just before it opens a call's socket, or a reconnect's, it posts
  `POST /api/v1/voice-recap` with the conversation to resume from (a reconnect: the call itself). The
  server builds the record with the replay route's own budget, fence and neutralizing, and holds ONE
  for 60 seconds; arming another replaces it.
* **The bridge's next fetch takes it, once.** The record goes into the prompt after the owner's own
  instructions and before the capability section, which stays the last thing the agent reads about
  what it may do; `prompt.fingerprint` is of the text actually served, and `prompt.recap` gives its
  number and counts. Never to a read token, and never into a fetch owed to a session this server
  opens itself — its hello, and read-aloud on this backend — which the bridge fetches the profile
  for as it does for a call: each such session is owed exactly one write-scope fetch, the first
  that arrives while it opens or within five seconds after, so a call opening beside one is still
  served. Arming waits (five seconds at most) while one of those is opening, and the hello is not
  asked while a recap is armed.
* **The page asks what became of it.** Once the session has started it asks
  `GET /api/v1/voice-recap/{id}` every half second, and three and a half seconds after the start —
  a deadline, whatever the answers before took — settles it with `DELETE`, which takes it back unless
  a fetch already served it, and answers which (asked once more if unanswered; each question gives up
  after 1.5 s). The conversation's first record waits up to eight seconds for that. Until then the
  line under the call says "Handing the agent N words from earlier"; served, "Caught the agent up
  with N words from earlier", and the start marker says `transport: "profile"`; not served, "Started
  fresh: the voice service did not take the recap", the seam and marker say "recap not taken", and
  Settings says the last call took no recap; when nobody can say, "Sent the agent N words from
  earlier" and no more. A reconnect says the same of its own session. A recap a call no longer needs —
  hung up before its socket opened or its session started, or a session that lost a turn — is taken
  back, and the answer to that still settles the start marker. A call started with no recap to hand
  over says so (`DELETE /api/v1/voice-recap`), so one an earlier page armed before a reload is not
  handed to it.
* **What "served" proves.** That the bridge fetched a prompt with the record in it while this recap
  was armed — not which of its sessions the fetch was for. One page talks to one bridge at a time,
  the hello is excluded, and the window is a minute, so in practice it is the session the page just
  opened: the same strength as a `replay_ack`.

The log says what happened to each recap by number and counts, never its words: `voice_recap
event=armed|served|withheld|withdrawn|expired|replaced`. Forgetting the conversations, one or all, or
the whole store, drops a recap still waiting.

### The page waits for you to stop speaking

`#512 voice-recap-private-stack`. A call was lost when the owner said "Hold on, let me interject…"
over a long summary: the speech service dropped every transcript of what he said (it drops input
transcripts that arrive after a turn completed and before the next starts), so the page, which judged
"he is speaking" only from transcripts, closed the microphone's segment mid-sentence with
`audio_end` to deliver a relayed chat message. The service took the message and never answered it,
and the page's guard reconnected ten seconds later.

So the page also listens to the microphone itself. Before it closes the segment to say one of its
OWN messages — a relayed chat message, or its word on a send card — it waits while either says he is
speaking: a capture buffer at or above `conversation.speech_hold_dbfs` (the RMS of 4096 samples,
against full scale) in the last 0.6 seconds, or a partial transcript of his that grew in the last 1.5
seconds (a final, or the turn completing, ends that at once). It waits no longer than
`conversation.speech_hold_cap_seconds` from when the hold began, so road noise above the level cannot
keep a relay from going; it holds nothing while muted, and nothing for a message the reader typed.
The status says "Waiting for you to finish speaking…", the connection details say how long each
message waited (or that it went at the cap), and the call-end record counts them
(`speech_holds`, `speech_hold_max_ms`, `speech_hold_capped`). The default level is a judgement — speech
close to a phone with the browser's noise suppression and gain control reads about -30 to -20 dBFS,
a quiet room under -60 — until in-car numbers say otherwise; client-config carries both as
`speech_hold: {level_dbfs, cap_ms}`.

The privacy note below applies unchanged: on this backend the earlier conversation goes to the
bridge, and on to whatever model it uses.

### Privacy

**Every new call re-sends earlier conversation content to the voice vendor** — ElevenLabs, or the
bridge and its model on the websocket backend — including Discord text written by other people that
the agent read out. That is why it is off by default, why the
Settings screen says it in those words, and why it deserves an explicit decision if any of that
content is sensitive.

### The one check that can answer the real question

Whether the vendor puts a `contextual_update` sent immediately after the initiation message in
context for the **first agent turn** is a property of the platform. Nothing in this repository can
settle it:

```sh
scripts/run.sh --smoke-agent --replay-check
```

Three conversations, so three times the cost. A states a nonce and its turns are recorded through
this server's own transcript API, exactly as the app records them; B opens WITH that record and
must return the nonce; **C is the control** — same question, no record — and must NOT be able to
answer, or the run proved the agent is fluent rather than that it remembers. All three outcomes
are reported separately, and "the vendor did not honour it" has an exit code of its own (21)
rather than being folded into a generic failure. It refuses, billing nothing, when this server has
no durable store.

**Until that check comes back green on a deployment, the interface must not claim a call was
resumed there.** `replay.transport = "client_data"` exists so the other path can be measured too:
it carries the text on the initiation message under `dynamic_variables`, which depends on the
agent's dashboard security settings permitting overrides and fails SILENTLY when they do not.
That variable only reaches the agent through a `{{vibe_talk_resume}}` placeholder in the prompt
pasted into its console, so on a call where the page replaces that prompt (`#272
voice-agent-instructions`, "Instructions for the voice agent") the placeholder is gone with it: the
page then sends the record as a `contextual_update` as well, straight after the initiation, and
keeps the variable on the initiation so nothing configured at the vendor goes missing.

## Live push

Everything else here is pulled: a question arrives, a channel is read, an answer goes back. This
is the exception, and it exists for two things — the app's channel view should update as
messages arrive rather than when something happens to poll, and a reply that lands mid-conversation
should be able to reach the voice agent on its own instead of waiting to be asked about.

Native Discord connects to Gateway v10 and pushes new messages in configured guild channels and
their visible threads. Enable **Message Content Intent** for the bot in the Discord Developer
Portal. Public threads are visible through the parent channel's permissions. A private thread
requires an invitation for the bot or **Manage Threads** permission. Configured REST polling
(`live_poll_seconds`) and cache refresh continue during a Gateway outage. The server logs
connection failures, reconnects where Discord allows it, and resumes the session where possible.

External adapters use `ingest.token` to push normalized events to `POST /api/v1/live/events`.
A polled provider can receive content-free change hints at `POST /api/v1/live/hints` to wake its
poller. A Slack provider can additionally deliver its own stream records at `POST /api/v1/live/tail`
([Stream records](#stream-records)). The same message going through a native stream and the poller
produces a single create event.

The browser learns `live_delivery: "off" | "poll" | "push"` from `/api/v1/client-config`, so a
push-only deployment with a zero poll interval still attaches its SSE stream. In push mode the
screen distinguishes "configured and connected to this server" from adapter health, which the
server cannot observe. Full pushed events are refused per channel when that channel's provider is
polled: duplicate delivery must not depend on two unrelated cursors happening to agree. Hints are
allowed beside polling precisely because they contain no message and create no second cursor.

### Change-hint acceleration

Some event sources are excellent wake-ups but incomplete message-create feeds: they omit bot
posts, retain only a short replay window, or expose a payload shape the chat provider already
knows how to normalize better. For those, send only:

```json
{"channel_id":"C0123ABCD"}
```

to `POST /api/v1/live/hints` with the ingest bearer token. The channel must be allowlisted and its
provider must have a nonzero `live_poll_seconds`; otherwise the route answers `404 unknown_channel`
or `409 channel_is_not_polled`. A newly queued hint answers `202`; another already pending hint
answers `200` with `{"accepted":false,"duplicate":true}`. Pending hints for one provider and
channel coalesce, including a short 100 ms burst window. The first hinted read is immediate after
that window; while hints keep arriving, later reads are spaced at least five seconds apart, the
same safety floor as configured polling. Each read advances through every create since the shared
cursor, so event volume does not require one provider request per event.

The resulting provider read uses exactly the same cursor as the periodic tick. It therefore cannot
publish a new message twice, and a missed hint merely postpones delivery until reconciliation.
Provider failure backoff still wins over a hint, so a noisy event stream cannot turn an upstream
outage into a request storm. Catch-up events are safe too: the poller seeds its cursor from current
history on startup and publishes none of that seed as new.

Once a hint producer is running, make `live_poll_seconds` the desired recovery bound rather than the
ordinary delivery latency (for example, `3600` for hourly reconciliation). Do not set it to zero:
the hint deliberately has no second provider client or cursor of its own to consume it.

A producer POSTs each hint itself, with the ingest token; the channel it names is the whole
authority an event gets, so a producer that tails one channel can only ever wake that channel.
The Python program that used to supervise an external event command and POST these hints
(`scripts/live-hint-adapter.py`, both modes) was retired by `#709 vt-live-tail-rust`: the server
supervises its stream tail itself (see Stream records below), and its last version remains in
git history for anyone wiring a different producer.

### Stream records

`#452 slack-live-ingest`. A content-free hint throws away the text the provider's event stream
already carried and reads the channel again through the provider: one more round trip per
arrival, and, while hints keep coming, at least five seconds between reads. For a Slack provider
each record of `slack.conversation tail --output=json --include-iris-seq-id` can instead be
applied as it stands: by this server's own supervised tail (below), or by an external source
POSTing it to `/api/v1/live/tail` under the ingest token.

The server checks every field before it uses any (a conversation, `ts`, user, bot, app, team and
subtype id each of its Slack shape, the conversation named consistently, the text at most 40,000
characters, the record at most 168,192 bytes) and names only the field when it refuses one: the
answer and a WARN line in the log say the field and the rule it broke (`field="slack_user_id"
rule="is not a Slack user id"`), never a value. The stream's `container_id` is the workspace and
the conversation (`T…:C…`); a bare conversation id is read too, and fields the server does not use
are ignored. A well-formed record with nothing to publish is acknowledged as `ignored`, never
refused: a client notice with no sequence number, a creation with no Slack message, a system event
such as a join, a reaction that names no conversation, and kinds the server does not read. A message
record becomes the `conversations.history` object a read would have returned and goes through the
same normalization, author lookup, mention names and thread mapping included, so a later read of
it is the same message; its text is untrusted third-party text, as a read's is. It is published to
every configured channel of its conversation at once, a thread reply as a reply, and offered to
the message cache as a push, whose text a later read proves whole: nothing in a record says its
text is the whole body, and the stream leaves out the files a message shares, which a read writes
as lines of the body. An `edited_ts` a record carries is kept as the message's edit time. What the stream does not
carry (files, reactions, an edit mark) arrives with the poller's next read of the message, as a
live update when it says more than the record did; a read of a message already pushed publishes
nothing new, and a record for a message already read is acknowledged as `known`.

A record at or behind the poller's cursor (for a thread reply, where the poller seeded the
channel), more than fifteen minutes old, or, before the poller has seeded the channel, more than
two minutes old, is history a page has read or the poller has published: acknowledged as
`history`, published to nobody, and never looked up. A stream that resumes from an old position
therefore never announces old words as news, however far back it replays. A `GAP` record reads every fed channel forward at once and relists it; a
`reaction.created` or `reaction.deleted` record wakes the poller, whose read reports the reaction
set as it stands (`#378 live-reactions`); heartbeats and other kinds are `ignored`; a conversation
that is not on the list is `unlisted`. Answers: `202` for a record that did something, `200` for
one that did not, `400` for a malformed one, which must not be retried as it is. `GET
/api/v1/live/tail`, under the same token, answers `{"conversations": [...]}`: what to tail.

**A chat bridge's own records** (`#708 vt-live-push`). A provider's event stream tailed as a
person leaves other bots' posts out, and for Slack it carries no reaction a bot adds, so a chat
bridge's replies and its 👀 and ✅ used to wait for a read of the provider, minutes under a rate
limit. `agentctl chat run` can POST a record of each message it posts and each reaction it adds to
this same route (its event sinks, schema `agentctl.chat-event.v1`; see `agentctl chat userguide`).
A post (`message.posted`) is checked as strictly as a stream record (its `message_id` and
`thread_id` resources of its `channel_id`, its sender a Slack user or bot id, its text bounded)
and becomes the history object a read would return, authored by the bridge's account as the record
names it, so a later read's copy is the same message by the same author. It is then published and
cached exactly as a stream record's message is; one that names no author wakes the poller instead.
A reaction (`reaction.added`; the emoji itself, or a Slack name such as `white_check_mark`) is put
on the copy readers were last given, or else the message cache's, as present, and goes out as a
live update at once: `published`, or `known` when the emoji was already there. It is "present", not
"one more", since a read may already have counted it; a second reactor of the same emoji is put
right by the next read. A copy that says nothing about reactions is taken as having none only
while it is under fifteen minutes old. A message the server holds no copy of is `hinted`: the
poller reads its set.

**The relist** (`ingest.relist_seconds`, off by default). The stream carries no edits, no
deletions and no other bots' posts. The poller's walk forward publishes the other bots' posts; the
relist reads each fed channel's newest page, and each thread a reply was pushed in recently (at
most `relist_threads`), on its interval, offers each read to the cache as a listing of the newest
end with its coverage (dated by the provider's `as_of` when it gives one), and compares it with what
readers were given: a message the read holds differently goes out as a live update, and one gone
from inside the read's span as a live deletion. A message created in the 30 seconds before the
read is never taken for a deleted one, since a provider may not list it yet, nor is anything
outside the read's own messages when the provider says it answered from an older copy; the margin
assumes the host's clock is within 30 seconds of the provider's. Its reads are counted under the
read reason `relist`. `#617 cold-load-first-paint`: each read asks for at most 19 rows (one page of
a bridge that answers twenty a call), since the edits and deletions it exists for are of the newest
messages, and a channel nobody has a live stream open on is relisted on every tenth pass only; a
page of fifty for every channel every 90 s had made it the largest spender of Slack's history
allowance. Two changes it does not publish: the last reaction removed from a message (a
read reports no reactions the same way whether there are none or it cannot say), and a stream
record that arrives after a read has already cached a later edit of its message, whose older text
goes out until the next relist.

How long a message takes from its record reaching the server to the live hub, measured on the
loopback Slack fake with a modelled bridge read latency (`tests/slack_live_ingest.rs`, module `measure`, four
messages each):

| Bridge read | Arrivals | Hint, median (max) | Record, median (max) |
|---|---|---|---|
| 0 ms | 6 s apart | 106 ms (107) | 3 ms (4) |
| 0 ms | 1 s apart | 4,003 ms (4,003) | 3 ms (4) |
| 300 ms | 6 s apart | 407 ms (408) | 3 ms (305) |
| 300 ms | 1 s apart | 4,304 ms (4,304) | 2 ms (304) |
| 1,500 ms | 6 s apart | 1,608 ms (1,608) | 3 ms (1,505) |
| 1,500 ms | 1 s apart | 5,503 ms (5,504) | 3 ms (1,505) |

A hint costs its 100 ms burst window and one bridge read, and arrivals closer together than five
seconds wait for the hint floor. A record costs a few milliseconds, plus one author lookup the
first time an author is seen (the maximum above). The time from a message being sent to its
record reaching the server is the stream's own and is the same either way.

**The server runs the tail itself** (`#709 vt-live-tail-rust`). Set `[ingest] tail_command` in
`vibe-talk.example.toml`'s `[ingest]` section: an argv template the server executes directly,
never by a shell, as its own user with its own environment, with `{channels}` (the
comma-separated conversations) and `{catchup}` (the saved stream position, or
`tail_initial_catchup`) filled in argument by argument. It keeps the position of the last record
it applied in `tail_state_file` (beside `[storage] path` when unset; an existing adapter state
file in the same `{"cursor": N}` shape is read as it stands, so a deployment keeps its position
across the move) and resumes from it, tails every conversation `GET /api/v1/live/tail` names
unless `tail_channels` fixes the list, asks again every `tail_channels_refresh_seconds` and
restarts the stream when the answer changes, skips a record the checker refuses as malformed
with the position moved past it, skips a line it cannot read at all (not JSON, or past the bound)
and reports it as a gap, and reports a stream that cannot resume from its saved position as a gap
with the position forgotten. With no conversation to tail yet it waits, pausing 1 s and doubling
to 30 s, and says so once; a stream that ends or a record that cannot be applied is restarted with
the same backoff instead of exiting for a service manager. There is no separate adapter process,
token file, or unit: size the server unit's memory and task limits for the server plus the tail
child (the vendor CLI's managed runtime measured ~1 GiB and ~800 tasks in its old unit). The HTTP
route stays for external sources (a chat bridge's event sinks); the parity test
(`tests/live_tail_parity.rs`) replays one recorded stream through the retired adapter's
forwarding decisions and through the in-server path and requires the same outcomes, the same
published messages, and the same saved position.

### Provider-adapter push

The adapter route has its own bearer token, distinct from both browser tokens. It accepts only
allowlisted channel ids, limits each JSON body to 64 KiB, and remembers the newest 1,024 event ids
per channel in memory. A retry is idempotent only while its id remains in that window in the same
server process: a restart or 1,024 later events permits it again, so consumers must still tolerate
an occasional duplicate. An accepted event answers `202`; a known retry answers `200` with
`{"accepted":false,"duplicate":true}`. A producer retries only a transport failure, `429`, or `5xx`,
never a permanent `4xx` refusal. An event the server can only hold in memory, because its state
store wouldn't answer the classification the event needed, is one of those `5xx` answers —
`503 store_unavailable` with a `Retry-After` — rather than an acknowledgement (`#3470`). A restart
would lose a held event, and an adapter channel is the one source nothing here can read again, so
the producer keeps responsibility for it and retries under the same event id; where the server's
drain published the held copy first, that retry answers as the known duplicate.

Delivery order is request-acceptance order. The adapter must keep at most one request per channel in
flight, wait for its response, and settle an uncertain result before sending the next event for that
channel. Event ids are opaque de-duplication keys, not sequence numbers, so concurrent requests
cannot be put back into provider order by the server.

Every event carries an opaque, stable `event_id` and a mandatory `historical` boolean. The latter
is a safety boundary: subscription catch-up is rendered but leaves the SSE payload's `replayed`
flag true, so old channel text is never announced to a live voice conversation as news. A producer
must say `historical: false` only when it knows the event arrived after its live subscription was
established.

```json
{"event_id":"provider-event-42","historical":false,"kind":"create","message":{"id":"9001","channel_id":"123","author":"Ada","author_id":"7","author_is_bot":false,"timestamp":"2026-09-18T12:00:00Z","spoken_time":"","reply_to":null,"content":"done"}}
```

A provider with threads says which thread each message is in, as its reads do: `message.thread`,
the record a timeline row carries, with `id`, `root_message_id` (or `null`), `is_root`,
`reply_count` (or `null`) and `reply_count_exact`. The server relays it untouched, and the page
places a live message by that record alone. A thread reply pushed into its thread looks like this:

```json
{"event_id":"provider-event-43","historical":false,"kind":"create","message":{"id":"9002","channel_id":"123","author":"Ada","author_id":"7","author_is_bot":false,"timestamp":"2026-09-18T12:01:00Z","spoken_time":"","reply_to":null,"content":"answered in the thread","thread":{"id":"thread-1","root_message_id":"9001","is_root":false,"reply_count":1,"reply_count_exact":true}}}
```

A message pushed WITHOUT a thread record is not known to be anywhere. The page draws it on Main,
where most such messages belong, and once the read behind it is done reads All to place it
(`reason=place`), after any read of the channel the page gave up on has been answered. A thread reply
pushed that way shows on Main until that read lands, which behind a slow chat service can be more than
a minute (`#308 live-reply-in-main`). A bridge that streams its answer by editing it while that read
is out has it placed with the text the read found, not the text it was first pushed with (`#316
late-counts-resurrect`). The same holds when a reply to the message is what places it
(`reason=reply-place`): a read of All sent before that one and landing after it does not put the
pushed text back, and a reply that read places after a newest page of Main took it out does not count
twice on its root (`#328 removal-outside-window`). So an adapter that can say where a message is should
say so in every create and update, not only in its reads.

Updates use `kind: "update"` with the complete current message. Deletes use
`{"event_id":"…","historical":false,"kind":"delete","channel_id":"123","message_id":"9001"}`.
They become `event: message_update` and `event: message_delete`; the page re-reads the authoritative
window while preserving its scroll position, rather than leaving a stale row or trying to patch a
derived combined row in place. A removal is believed from then on: the first newest page to land
takes the message out, even one sent before the removal (`#316 late-counts-resurrect`), and even a
message older than that page reaches back to (`#328 removal-outside-window`). One answered after the
removal does not carry the message, and its cursor is past the deletion, so the re-read, which
continues from that cursor, would never report it. Creates remain `event: message`, so existing
polling producers and older clients keep their wire contract.

SSE resume ids are event ids, not message-order cursors. Adapter ids are namespaced with `push:` on
that internal wire so even a numeric provider event id cannot be mistaken for a numeric message
cursor. If `Last-Event-ID` is still in the bounded tail, the hub replays exactly what followed it,
including edits and deletes. If an opaque id has fallen out, the server emits `event: reset` and
ends the stream; guessing a partial replay would hide a gap. The same rule applies to polling's
numeric ids: numeric comparison cannot prove that the bounded tail did not evict an intervening
message.

### Discord REST polling

With `discord.live_poll_seconds` set, a background task reads each allowlisted channel on that
interval and publishes whatever is newer than a per-channel snowflake cursor. The poller and the
Gateway share the same live feed, so a poll that sees a message the Gateway already delivered
does not publish a second create.

Three rules in the loop are correctness, not tuning:

* **The first tick seeds the cursor and publishes nothing.** Otherwise the first poll after a
  restart republishes the whole recent window, and a page that attaches a second later is shown
  existing history labelled as newly arrived — and relays it into a paid conversation as news.
* **A failed fetch does not advance the cursor** past anything it did not publish. Whatever
  arrived during the outage is published once it recovers, rather than skipped.
* **Every tick after the first walks FORWARD from its cursor**, with Discord's `after`, rather
  than re-reading the most recent `default_fetch_limit` messages. Re-reading the newest window and
  then moving the cursor to the newest of them drops everything in between the moment a channel
  produces more than one window between two ticks — silently: no gap event, no warning, and a page
  and an agent simply missing lines. Walking forward cannot lose them.

**Thread replies a provider reads apart are published too.** Slack's `conversations.history`
lists no thread reply, so for a whole Slack conversation the first page of each tick also carries
the thread replies posted since the previous tick (see [Live thread replies](#live-thread-replies)).
Those replies never move the poller's cursor for the parent channel. Native Discord uses
Gateway events for thread replies and REST timeline refresh to recover replies the stream missed.

**And a bound on catching up, because "read until caught up, whatever it costs" is a request storm
against a shared rate limit — and obeying `Retry-After` buys time, not quota.** One tick walks at
most four pages per channel — 200 messages at the default — and stops. Nothing is skipped: the cursor only ever moves past
what was actually published, so the next tick continues where this one stopped. Being stopped by
that ceiling is logged **once**, at WARN, on the way into it, and the recovery is logged too;
delivery is running late and that is worth seeing, but it is lateness, not loss.

**A failing channel backs off** by doubling up to sixteen intervals, and that is pinned by a test
that measures how long the loop actually waited against a healthy control. It has to be measured,
because deleting the line that applies the backoff changes nothing else observable: the loop still
fetches, still publishes, still recovers, still logs.

**And when the failure is a rate limit, the backoff does not undercut it.** A 429 during a tick is
first waited out by the client itself (see "Discord rate limits"); what reaches this loop is a
limit that did not clear inside that budget, still carrying Discord's outstanding `retry_after`.
The loop waits the larger of its own doubling and that number, so the two are one mechanism at two
scales rather than two rival opinions about when to come back. That is measured too: after a
single failure the doubling alone says twenty seconds, which is not long enough for a limit that
asked for forty-five.

### The page keeps the ElevenLabs conversation socket

The server relays nothing to the vendor. It mints a signed URL and that is the end of its
involvement; the browser holds the conversation. Moving that socket server-side would turn
vibe-talk into an always-connected, **billed** conversation holder whose cost accrues while nobody
is in the car, and would put third-party channel text on a vendor socket no human is looking at.

**The cost of that decision, stated plainly: contextual updates reach the agent only while the
page is open.** Close the tab and the channel keeps moving, this server keeps ingesting, and the
agent hears nothing until somebody opens the app again and asks.

### The stream

`GET /api/v1/channels/{id}/stream` is Server-Sent Events, and is an ordinary read in every other
respect: same bearer token, same read scope, same channel allowlist. A channel outside the
allowlist gets `404 unknown_channel`, never a `200` that streams nothing — on a stream those two
are indistinguishable forever.

* Every event carries `id: <message id>` and `event: message`, and a payload of
  `{message, self_posted, client_key?, replayed, from_tail, untrusted_content_notice}`. The notice is
  the same one `/messages` carries: a pushed message is third-party text exactly as a fetched one is.
  `client_key` is present only on a message this server posted for a request that carried an
  `idempotency_key`, and is that key: the page that sent it settles a send whose answer it lost by
  asking `POST .../reply/outcome`, which posts nothing, and it asks the same once per load for every
  send it left unconfirmed (`#468 send-dedupe`).
* **`replayed` says whether the event came out of the tail or off the wire just now**, because on
  the wire those are otherwise identical. Every attach that carries no `Last-Event-ID` — a fresh
  sign-in, a channel change, the reconnect after an `event: reset` — is handed the whole tail, and
  a page that could not tell would announce up to two hundred old messages to a live conversation
  as news. An adapter's catch-up is `replayed` too. See "What the page does with it".
* **`from_tail` says the event was published before this stream attached**, so any channel read
  begun after the stream's response arrived has already seen it. An adapter's catch-up arriving
  after the attach is `replayed` without being `from_tail`: it may be newer than every read the
  page has made.
* **Reconnection.** The browser sends `Last-Event-ID`; the server replays only what came after it,
  from a bounded tail of the last 200 published messages per channel. The receiver is attached
  *before* the tail is read, under one lock, so nothing can slip between the two.
* **Falling behind.** A subscriber further behind than the broadcast buffer gets one
  `event: reset` and the stream **ends**. The page re-reads through the paged route rather than
  resuming short: a silent gap is the one outcome this design must not produce.
* `Cache-Control: no-store`, and `X-Accel-Buffering: no` so an nginx-shaped proxy does not buffer
  the response into nothing.
* **In the access log it leaves exactly one line, at attach, with `millis=0`.** The middleware
  returns as soon as the status is known, which for a streaming body is before the first event.
  A stream held open for an hour still logs zero. That is pinned by a test so nobody reads it as
  an instant request.

### The stream of every channel

`GET /api/v1/live/stream` (`#337 voice-relay-silent`) carries every listed channel's events in one
stream, for a page in a call. A message arrived in a channel the owner watches while he was in a
call, and the call never heard of it: the page followed one stream, the channel on screen's, so a
message anywhere else could not reach the agent however Arriving messages during a call was set. It is the same read
scope, the same `Cache-Control: no-store` and `X-Accel-Buffering: no`, the same one access-log line
at attach, and the same payloads, each judged against the noise rules and rendered as that
channel's own stream would. What differs:

* **Nothing of the past on a fresh attach.** A page in a call wants what arrives during it; every
  channel's history is not that. The first event is an `id:` and nothing else, the place it starts,
  so a page that drops before any message arrives still has a cursor to resume from.
* **One cursor over every channel.** Each event's `id:` is the stream's own cursor — the order the
  hub published everything in, under a name for this server process — not the channel's message id.
  A page sends the last one back as `Last-Event-ID` and gets exactly what followed it in every
  channel, as `replayed` and `from_tail`, from a tail of the last 512 events.
* **A cursor it cannot resume from gets one `event: reset` and the stream ends**: one another
  server process handed out (this one restarted), one past what was published, or one whose
  successors have fallen out of the tail — and so does a subscriber more than 256 events behind.
  The page then starts again from now, at once, and says in the transcript that a message may not
  have been read out.
* **A channel off the list is not carried.** Its event goes out as a bare `id:`, which moves the
  cursor past it and says nothing else; a channel taken off the list during a call stops being
  carried at once.

### What the page does with it

The app reads the stream with `fetch` and a reader over the response body, **not** `EventSource`:
`EventSource` cannot carry an `Authorization` header, and the usual workaround puts a bearer
credential in a query string — in every proxy log and in the browser's own history, which is the
exact thing `/api/v1/signed-url`'s `no-store` and the page's `redact()` exist to prevent.

Arriving messages are rendered by the same element construction as fetched ones, de-duplicated
against the rows actually on screen, and — in either of the two speaking modes — **spoken** into a
live conversation as a `user_message`.

**A replay costs a read only when no read has seen it.** On a threaded channel a live message
re-reads the active view, because the server owns thread membership and counts. A replayed message
does not when the store already holds it: the replayed copy is the message as first published, so
the store's copy is at least as new and is kept, and a row the to-do filter hid stays hidden. Nor
does it when a read that post-dates the message has landed: for a message `from_tail`, any read
begun after the attach; for an adapter's catch-up, only one begun after it arrived. A read that
failed saw nothing. Otherwise the message waits for the next read to land. With none on the wire,
the channel pane starts one, which merges it and the rest of its burst; the voice pane starts none,
because entering the channel reads it. A read already out when the burst arrives — a channel change
reads before its stream attaches — is asked, when it lands, which of the burst its page contains,
and one more read follows only for the rest. A reply in another thread is never on the main view's
page, so it costs that one more read. A failed read queues nothing: what waited on it waits for the
poll's read. A warm reload replaying its tail makes no channel read on the voice pane and only its
entry read on the channel pane; a reload that reopens on the channel holds that read until the
stream has attached, so it answers for the whole tail. An edit or removal from the tail waits the
same way, for a read begun after the attach, because a page's copy of a message says nothing about
which edit it has seen. The un-threaded channel view still re-reads for a replayed message that
arrives during a read, as it does for a live one.

**A refresh asks only for what changed** (`#203 incremental-refresh`). Once a view has been read,
the page holds that read's `next_after`, in memory only, and a refresh sends it back as `after=`;
the answer carries only what changed and is folded into the channel's store as a delta — rows it
does not mention are unchanged, never taken as deleted, removals arrive as `deleted` ids, and the
view's coverage and walk-back cursor stay as they were. Where the channel's deltas are complete (a
bridge with a change record), the poll, a live message, a live edit or deletion, pull-to-refresh,
and coming back to a page hidden for fifteen seconds or more are all deltas. Where they carry
additions only, the forty-five-second poll and pull-to-refresh stay full reads, so edits and
deletions are no slower than before — except an edit to a reply in Slack's All view, which the
server rereads only when that thread's root moves or every fifteen minutes (see "The flat view
rereads only threads that moved" in Slack's Limits) — and deltas serve live arrivals and the
return to the page. A
full read still happens on entering a view, changing channel, a stream reset, an expired or
mismatched cursor (`410 cursor_expired` or `400 cursor_mismatch`, answered at once with a full read
rather than a failure), a delta still saying `more` after four pages, and every fifteen minutes per
view. A cold start always reads in full: no cursor is saved to the device. An answer carrying `as_of`
more than two minutes old makes the freshness pill say the service is slow, with that time, instead
of claiming the list is current. An edit or removal replayed from the tail is answered only by a
newest page or a complete delta.

**The poll does not read again while the server is still reading what the page gave up on**
(`remote-ops-audit` W7). The page stops waiting for a read of the channel after twenty seconds and says
the service is slow, but the server's own read of the provider runs on to fifty, and behind a bridge
that read is a scan of the whole space. So the poll does not read that view again until the read given
up on answers or fails, or fifty seconds have passed since it was sent, or a live event for its channel
arrives; one that arrived while the page was still waiting means the poll is never put off at all.
Nothing else waits: a pull to refresh, entering a channel or a view, coming back to the page, a re-read
after a change, a stream reset and an edit or removal out of the stream's replay tail all read at once,
as before, because each may need what no answer sent before it can carry. A poll put off this way
leaves no loading line behind. The read given up on is not aborted: if its answer lands later it is
drawn, unless a live event for its channel has arrived or another read of the channel has been sent
since, either of which is newer. The read of All that places what the live stream delivered without a
thread record (`place`, `#308 live-reply-in-main`) waits as well: it is not sent while a read of the
channel the page gave up on may still be answered, and goes when that answer lands or fails. Given up
on itself, it is kept the same way: its late answer is used, and until it comes the poll of the view
on screen is put off, since All's answer brings that view up to date too.

**A refresh that brings nothing draws nothing, and a hidden page waits** (`#226
page-energy-profile`). When a delta changes nothing — no message, deletion, read state, thread,
count or notice — and every row on screen is the one a redraw would build, the rows stay as they
are; only the freshness pill moves. A refresh nobody asked for (the poll, the read behind a live
message, coming back to the page) shows its loading line over the rows only once it has been out
for a second; the pill says "refreshing…" from the start. While the page is hidden — another app
in front, the phone locked, the window minimized — the poll does not run, a live message goes into
the channel's store with no row drawn and no read made, and an edit or removal waits the same way;
after two minutes hidden with no call the live stream is closed, which ends its keep-alive every
fifteen seconds. Coming back draws what arrived from the store, reads once what changed, polls at
once if the poll came due meanwhile, and reopens the stream from the last event it saw, so nothing
in between is skipped. Until the stream is back the pill says "Updated" rather than "Live ·
updated". During a call the stream stays open and the agent hears what arrives, as before.

**`user_message`, not `contextual_update`, and that is the substance of the feature.** A
contextual update injects text into the agent's context *without consuming a turn*: the agent
silently knows a message arrived and says nothing about it until asked. That is right for a
background note, which is what this used to be, and it cannot satisfy "read new" — the point of
having the call open is to be *told*. A `user_message` consumes a turn, so the agent answers out
loud. It deliberately does not go through the page's own `sendUserMessage`, which renders what it
sends into the transcript as the reader's words: nobody said this, and putting it under "you"
would be a false record of the conversation.

**Three modes, not a toggle, and the default speaks.** `off` is silence; `gist` has the agent say
in one sentence what arrived; `full` has it read each message out word for word. They differ only
in the **task sentence** at the head of the turn, and that sentence comes *first* — ahead of the
quoted text and its `BEGIN`/`END` fence — so that no line written by a third party is ever the most
recent instruction in the turn. Both of them end with "Then stop": this is an interruption of a
conversation already in progress, and the agent's job is to say the one thing and hand the floor
back. The default is `gist`, which is a **reversal** of the earlier off-by-default and is the
owner's explicit choice; the screen says so beside the control and in its help entry, because a
setting that spends money without being asked for on the day must be legible rather than
discovered from a bill. The storage key is unchanged on purpose — a stored `"off"` is still a mode,
so an explicit earlier refusal is not overturned by the rename, while the old `"on"` falls through
to the default it now means.

**A burst is one turn.** Arrivals are held for `RELAY_COALESCE_MS` and sent together. A coding
agent posting four lines in two seconds would otherwise take four spoken turns, one after another,
each interrupting the last and leaving no gap to answer in. Both guards below are re-checked at
the flush as well as at the door, because the call can end and the reader can press Off inside
that window. A turn carries at most eight messages (`RELAY_TURN_MAX_MESSAGES`); the rest of a
larger burst waits for the next turn, which goes once this one's answer has been heard out, each
message still read out once.

**Every watched channel, each message once** (`#337 voice-relay-silent`). A call follows the stream
of every channel (above) besides the channel on screen's, from when it connects until it ends, and
relays from either under the same guards. A message the call has taken is not taken again in that
call, whichever stream brings it, so a message in the open channel, which both carry, is read out
once. A stream that dropped during a call resumes from its cursor, and what it then replays was
missed, not history: a replayed message is relayed when the attach resumed from a cursor and the
message was posted after the call connected, less a minute for clocks that disagree. A server
without the stream of every channel answers 404, is not asked again, and the connection details
say that only the channel on screen is read out.

**Never into an answer** (`#330 voice-long-turn-drop`). A relayed message waits while the assistant
is answering or its audio is still playing, on either protocol, and the status line says how many
are waiting; see "How a call ended" for the rest. The hosted vendor's protocol says nothing when a
turn ends, and a `user_message` sent while its agent answers cuts the answer, so there a relayed
turn also waits for the agent's answer to the relayed turn before it (`#337`): until some of that
answer, its text or its audio, has arrived, nothing more of it has for 1.5 seconds
(`RELAY_ANSWER_SETTLE_MS`), and its audio has been heard out — or, with Sound off, has had as long
as it takes to play — plus the 600 ms after it. A relayed turn that draws no answer at all holds
the next for 20 seconds (`RELAY_ANSWER_WAIT_MS`), and the connection details say so.

**Never dropped in silence** (`#337`). A message still waiting when the call ends — behind an
answer, or for its burst to gather — goes nowhere, not into the next call, and the transcript says
so with a **not read out** line naming how many and in which channels, as do the connection
details. So does a relayed turn that went to the agent and drew none of its answer before the call
ended (`#352 voice-reconnect-on-bridge-error`): a voice service that lost the turn, or a hang-up
while the agent was still taking it in. An answer that had begun counts as read out, even if the
call cut it short. So does a stream reset during a call, which says the gap cannot be filled: the channel is
re-read and complete, but whether the call heard what fell into the gap cannot be known. Turning
Arriving messages during a call off lets go of what was waiting, and the connection details count it.

**Never the owner's words** (`#353 relay-echo-as-owner`). A relayed turn is the page speaking on the
channel's behalf, so it is not drawn in the transcript or filed under "you" — and neither is its
echo. A `vibe-talk-v1` bridge echoes every prompt back as a user transcript; the echo of a relayed
turn, or of the page's own word on a send card, used to be drawn as a "you" row and stored as the
owner's turn, so the record, and the recap a resumed or reconnected session is handed, said he had
read the channel's messages aloud. The echo is now matched to the turn on the wire, however long
that turn waited to go, and answers for that one prompt: the owner saying the same words again
still shows. The hosted vendor's protocol is unchanged.

**Two controls over one value.** The bar carries **Read new**, a button that cycles
off → gist → full → off, because the strip has room for a `.bar-button` and not for a
`.bar-select`; Settings carries the same three as a named `<select>`, where there is room to say
what they mean. Both go through one function that writes the key and redraws the other, so the two
cannot disagree about which mode is in force.

Four guards on the relay, all load-bearing:

* **A replay tail is never relayed.** The stream opens with what the server already published, up
  to 200 messages, and every attach without a `Last-Event-ID` gets all of it. Those rows belong on
  screen; announcing them says "a message was just posted" about text that may be hours old, in a
  burst, into a conversation billed by the minute — the same "existing history labelled as new"
  failure the seeding tick exists to prevent, arriving through the other door. What a stream
  replays on resuming from its cursor during a call is the exception (above): that was missed, not
  history. One that lands while the tab is shut is never heard.
* **Self-posted messages are never relayed.** `ops::reply` posts as the bot and the poller reads
  that post back; relaying it would have the agent hear its own answer as news and answer it, in a
  loop that bills. The ids this server posted are recorded and travel with the message as
  `self_posted`. It is deliberately not an author comparison — this server does not know its own
  bot's user id, because `HttpDiscordClient` never calls `/users/@me`.
* **The mode.** `off` is silence. The other two both speak, and both therefore cost a turn of a
  conversation the reader is already having.
* **A live socket.** There is nowhere to send it otherwise, and queuing it for the next call would
  deliver stale news at the start of a conversation about something else.

## Conversational voice providers

The server chooses a conversational provider through `[conversation]` and returns one common
`VoiceSession` from `GET /api/v1/voice-session`. The page uses the returned `provider` as its
display name and the returned `protocol` to select the wire adapter. It does not infer a provider
from the URL or use signed-URL vocabulary in provider-neutral errors.

The deployment-managed `vibe-talk-v1` WebSocket carries JSON control frames and raw 24 kHz,
16-bit little-endian mono PCM binary frames. The server first sends
`{"type":"session_started","greeting":true|false}`. A voice client then sends `audio_start` and,
when `greeting` is true, withholds microphone frames until the first `turn_complete`. Typed input
uses `{"type":"prompt","text":"…"}`. A client switching from an open microphone to typed input
sends `audio_end`, waits for `turn_complete`, and then sends the prompt; after that response's
`turn_complete`, it sends a fresh `audio_start` before resuming microphone frames. Server output is
`transcript`, `turn_complete`, `error`, or binary PCM. `quit` ends the session. The page closes the
segment only once any spoken turn already under way — the owner's words or the assistant's answer
— has completed, and both sends that `audio_end` and resumes microphone frames only a moment after
every `turn_complete`, the greeting's included; see "How a call ended".

A client may send `{"type":"interrupt"}` at any time after `session_started`. During a turn, the
server stops the response, drops that turn's remaining PCM and transcripts (including any already
queued), and answers with exactly one `{"type":"turn_complete","turn":N,"interrupted":true}`; the
next prompt on the same socket is turn N+1. When nothing is running, `interrupt` is ignored.
Either way, every accepted prompt receives exactly one `turn_complete`, so a client that waits for
it knows no later frame belongs to the interrupted turn. An `error` frame promises no following
`turn_complete`, so a client should treat it as the end of the session. An `error` whose message
ends in "; reconnect" — "turn 4 never started after an interrupt; reconnect" — says the session is
lost and asks the client to carry the conversation on a new one; the page does so, within a bound
(`#352 voice-reconnect-on-bridge-error`; see "How a call ended"). A server that predates
`interrupt` answers it with an `error` frame. A client should still bound its wait for a prompt's
first output rather than trust every server to answer: read-aloud abandons a session that returns
no audio within 15 seconds of a prompt and repeats the read once on a fresh one. A turn that a
server completes with neither audible audio nor assistant text is reported to the listener as the
service not responding, so a server that cannot produce speech should send `error`, not silent PCM.

A `transcript` frame is `{"type":"transcript","role":"user"|"assistant","text":"…","turn":N,
"final":true|false}`. `final` is optional and defaults to `true`, so a provider that sends only
finished text needs no change. A provider that streams recognition should send its current
hypothesis as `final:false` as soon as it has one, rather than holding text until the turn ends:
the page shows it immediately and replaces it in place as it improves. The page keeps one row per
`(turn, role)` — a corrected hypothesis replaces the words it corrects, a fragment is appended, a
repeat of text already held changes nothing — and stores that row once, when the turn completes.
The same words in a later turn are a new row. A frame without `turn` cannot be matched and is
treated as its own turn.

**Capabilities, and the replay frame** (`#331 resume-on-websocket`). `session_started` may carry
`"capabilities": ["replay"]`: the optional client frames this server accepts, by `type`. Absent or
empty means none, and a client ignores a word it does not know. A client never sends an optional
frame to a session that did not list it, because a server that predates one answers it with
`error`, which ends the session. vibe-talk asks a bridge for this list before any call — one
session, read `session_started`, send `quit`, nothing else — and offers the owner Resuming only
when the list holds `replay`.

`replay` is the one optional frame so far. To a session that listed it, a client resuming an
earlier conversation sends, as its **first frame after `session_started`** and before `audio_start`
or any `prompt`, at most once per session:

```json
{"type":"replay","text":"You are resuming an earlier voice conversation with this same user. …","lines":12,"dropped":3,"words":412}
```

`text` is the whole payload, exactly as `GET /api/v1/conversations/{id}/replay` renders it for every
backend (the hosted one gets the same text as a `contextual_update`): a preamble telling the agent
it is resuming, not to answer or read back what follows, and — when lines were dropped — that the
record is incomplete; then the record, one `you:`, `agent:` or `sent to …:` line per turn, oldest
first, fenced as untrusted text because it quotes channel messages. It is already inside the
server's `replay.max_chars` and `replay.max_turns`. `lines`, `dropped` and `words` describe it, for
logs. A bridge should give `text` to its model as context — a system or context message, not a user
turn — before the agent says anything, and a bridge that greets should wait for the client's first
frame before it does, since a resuming client sends this one at once.

The server answers every `replay` with exactly one
`{"type":"replay_ack","accepted":true}` once the record is in the model's context, or
`{"type":"replay_ack","accepted":false,"reason":"…"}` when this session will not use it (too long for
its model, a mode that keeps no context). `replay_ack` is not a turn: no `turn_complete` follows it,
and it opens none. The page says "Caught the agent up with 412 words from earlier" on an accepted
one and "Started fresh: the voice service refused the recap" on a refusal; with no answer it keeps
saying it sent them. Answer promptly: the page files nothing of the call until the answer comes, for
five seconds at most, so that the call's start marker can say what it was. A bridge that does not
take the frame simply does not list it. The page sends `replay` only after the first
`session_started` on each socket — a call's first, and a `#352` reconnect's new socket: a
replacement session on the same socket is sent none, and the page says it started fresh.

`vibe_talk::testing::FakeVoiceBridge` is a loopback bridge that does all of this, for either answer,
and `tests/replay_bridge.rs` holds the server and the frame to it.

**What a server should do for a long answer** (`#330 voice-long-turn-drop`). A long spoken answer
was lost — no text on screen, then the call ended midway — and every mechanism found that could
do that sits partly in the server. The page no longer sends `audio_end` into an answer still being
spoken, keeps whatever text of a cut turn arrived (marked "(cut off)"), says when a turn played
audio with no text, and records the server's close reason. A `vibe-talk-v1` server should, in turn:

* **Cut only on `interrupt`.** An `audio_end` while an assistant turn is still running closes the
  microphone segment after that turn; it is not a request to stop the answer. Older pages sent one
  into a long answer to deliver a relayed message.
* **Never discard what was spoken.** On an interrupt, an `error` or a close, send the assistant's
  words up to the cut as a final `transcript` before the interrupted `turn_complete` or the `error`,
  and drop only the PCM. A bounded wait for the backend to confirm a cut may end the session, but
  not before that text has gone.
* **Fall back to the model's text.** When the backend yields audio for a turn and no transcript of
  it, send the text the model generated instead; the page otherwise shows "spoken reply — no text
  received" and reports `audio_without_text`.
* **Never drop text or control frames for audio.** When the outbound queue is full, give
  `transcript`, `turn_complete` and `error` priority over PCM, or slow the audio; do not end the
  call because audio could not be queued.
* **Do not time out a client still listening.** An answer generated faster than it is played can
  take a minute to hear; an idle timer that starts at the turn's end can close the session while the
  listener is still hearing it. Count idleness from when playback could have ended, or let the
  client's microphone audio refresh it.
* **Say why the session ended**, in the close frame's reason or an `error` frame — the page records
  it as `close_reason` — and log every session end on one line with the reason, the turn, the time
  since it opened and the last frame the client sent.

### Relaying the voice socket

A deployment-managed bridge authenticates nobody (`#553 voice-ws-relay-auth`). Behind a front door
that sends `/ws` straight to it, anyone who can reach the door can talk to the voice agent and its
chat tools, and a second server that wants the same bridge for read-aloud has nothing to present.
Set `conversation.relay_upstream` and the bridge can stay on loopback:

* `GET /api/v1/voice-session` hands the page `/api/v1/voice-socket?…&ticket=…` instead of
  `conversation.websocket_url`, keeping that URL's query (`mode`, `tools`) and adding a ticket: 256
  random bits, single-use, good for five minutes (the microphone prompt may come between). A browser cannot put `Authorization` on a WebSocket,
  so the ticket stands in for the write token the voice-session call itself required.
* `GET /api/v1/voice-socket` admits the socket on that ticket, or on the voice-only token
  (`auth.voice_token`, sent as `Authorization: Bearer`) — and on nothing else, not the read or the
  write token. It dials `relay_upstream` with the caller's query (less the ticket) before accepting
  the upgrade, so a bridge that is down is a `502 voice_relay_unreachable`, then copies frames both
  ways until either side closes, close codes and reasons included. A voice-token caller never gets
  chat tools: of its query only `mode` is forwarded, and any tools parameter is stripped from
  `relay_upstream`'s own. At most sixteen sockets are relayed at once (`503 voice_relay_busy`), and
  a page that sends nothing, not even a pong to the relay's ping every 20 seconds, for 45 seconds
  is closed on both sides, as the bridge's own keepalive would have closed it.
* The voice-only token opens no other route: every `/api/` route and `/mcp` refuse it as an unknown
  token. Hand it to the other server, whose `[read_aloud]` names this relay as `websocket_url`, the
  token's file as `websocket_token_file`, and, when this server's certificate comes from a private
  authority, that authority's PEM as `websocket_ca_file`. Both files are read at each connection.

With the relay in place the front door needs no route of its own for the bridge: the page's socket
goes to the app like every other request.

### Repeatable live spoken-read acceptance

`scripts/voice-read-acceptance.py` is the provider-neutral live check for
`#47 read-aloud-overlong`. It connects directly to a configurable `vibe-talk-v1` WebSocket, opens
a fresh session per trial, sends the supplied prompt exactly, and requires a non-interrupted
`turn_complete`. The default acceptance is ten trials, no more than 15 seconds of PCM audio
between meaningful assistant transcript changes, and no more than 0.09 audio seconds per final
assistant transcript character. Streaming hypotheses are reconciled with the same cumulative,
repeat, correction, and fragment rules as the page; repeated text and user recognition do not
reset the assistant-progress clock. A promised greeting is allowed to finish before the measured
prompt is sent, and its empty audio segment is closed before the prompt boundary is measured.

The live run may consume provider time and is never part of an automated suite:

```bash
VIBE_TALK_VOICE_WEBSOCKET_URL='wss://voice.example.test/session' \
  scripts/voice-read-acceptance.py --prompt-file exact-read-prompt.txt
```

`results.json` is updated after every trial under
`debug/voice-read-acceptance/<UTC timestamp>/` by default. It retains each binary-frame and
transcript-change timestamp, PCM byte and duration counts, the maximum wall-clock span as a
diagnostic, every threshold verdict, and only lengths for the exact prompt and final transcript.
It does not retain prompt or transcript words, a prompt fingerprint, or any part of the WebSocket
URL. `--wav` additionally keeps one 24 kHz, 16-bit mono WAV per trial for ASR replay; those files
contain the spoken content and must be handled accordingly. `--out`, `--trials`, both thresholds,
and all three timeouts are explicit CLI overrides. Run
`scripts/voice-read-acceptance.py --self-test` for the
offline metric, transcript-merge, interruption, re-answer separation, privacy, and WAV controls;
it opens no socket.

The same runner has an explicit two-turn mode for `#37 read-aloud-cut-truncation`'s 0-of-2
re-answer probe. Keep prompt A, its source A, a different prompt B, and its different source B in
four UTF-8 files; none is accepted as a command-line value. Supplying all three additional file
flags selects this mode, while omitting all three preserves the ten-trial full-read mode above:

```bash
VIBE_TALK_VOICE_WEBSOCKET_URL='wss://voice.example.test/session' \
  scripts/voice-read-acceptance.py \
  --prompt-file origin-prompt.txt \
  --source-file origin-source.txt \
  --follow-up-prompt-file follow-up-prompt.txt \
  --follow-up-source-file follow-up-source.txt
```

Each of the default two trials opens a fresh socket, drains any greeting, sends prompt A, and sends
exactly one `interrupt` after receiving 2.0 accumulated seconds of PCM. It requires exactly one
interrupted completion for A, then sends prompt B on that same socket and requires the immediately
following turn to complete naturally with audible audio. The B assistant transcript stays in
memory. After the page's word normalization, ordered-word LCS coverage must be at least 0.85 for
source B, strictly below 0.15 for source A, and have a B-minus-A margin of at least 0.70. B must
also contain no contiguous eight-word source-A span that does not occur in source B.
`--interrupt-after-audio-seconds`, the three coverage bounds, the span width, and `--trials`
override those defaults; every duration override must be positive. A partial set of re-answer file
flags is rejected, and `--wav` is unavailable in this mode.

The re-answer `results.json` retains only counts, ratios, timings, turn IDs, and pass booleans. It
does not retain input or transcript text or fragments, file names, stable fingerprints, or any part
of the WebSocket URL. A green full-read report still proves only the properties it measured: the
operator must establish separately that the source message (not merely its instruction wrapper) is
about 1,000 characters. Do not treat either runner mode alone as the whole
`#47 read-aloud-overlong` acceptance.

This protocol is deliberately public and provider-neutral. Authentication, endpoint discovery,
and the implementation behind a deployment-managed socket belong in deployment configuration and
private operations documentation.

Both hosted and deployment-managed conversational providers should use the checked-in
instructions under [`prompts/`](prompts/): the scope-neutral
[`voice-agent-system.txt`](prompts/voice-agent-system.txt) followed by exactly one of three
sections: [`voice-agent-read-only.txt`](prompts/voice-agent-read-only.txt) for a read credential,
which tells the agent plainly that it can read but cannot send; or, for a credential that may post,
[`voice-agent-send.txt`](prompts/voice-agent-send.txt) while the owner has "Ask me before the voice
agent sends" on — propose, say the tool result's read-back (`To {channel}: {text}. Send it?`)
word for word, say only "One moment." on a yes, and leave the confirmation and its result to the
voice page — or
[`voice-agent-send-direct.txt`](prompts/voice-agent-send-direct.txt) with it off — post when asked,
ask no confirmation question, and say it was sent only on a `SENT` result. The prompt follows the
credential because an agent told it may send while holding a read token promises a send, has it
refused, and then invents a reason; it follows the setting because an agent given the wrong send
rules either asks a question nobody wants or announces a send that is still waiting. Keeping the
prompt beside the protocol makes changes reviewable and prevents one provider from silently
receiving a different role or chat-sending policy. `GET /api/v1/voice-agent` serves it as data:
the prompt `id`, `version`, `variant` (`read`, `write-confirm` or `write-direct`; `read` exactly
when `write_available` is false), a `fingerprint` of its text, and the assembled text itself,
beside `ask_before_send`, the chat provider's display name, the operator's time zone, the MCP path,
and every MCP tool with its `access` (`read`/`write`), whether it `requires_confirmation` (for
`post_reply`, exactly when the owner has the agent ask first), and whether it is `available` to the
credential that asked. That answer is derived from the same manifest and the same scope filter as
`tools/list`, so the two cannot disagree; a read credential is told that sending exists but is not
its to use. The text carries the owner's own words when he has saved any in Settings (`#272
voice-agent-instructions`): his edited copy in place of `voice-agent-system.txt`, then his
additional instructions under
[`voice-agent-owner-instructions.txt`](prompts/voice-agent-owner-instructions.txt), and the
capability section always last, chosen as above, so no edit decides what the agent may do. Two
booleans beside the text, `system_prompt_edited` and `additional_instructions`, say which; with both
false the text and its fingerprint are exactly the shipped ones. A bridge that attaches this server's `/mcp` endpoint to its model should fetch the
profile with the same credential it gives the MCP client. It may also load the public file at
deployment time; its endpoint, credentials, and provider-specific tool transport remain outside
this repository. Changing any of the prompt files means bumping `PROMPT_VERSION` and every pinned
fingerprint in `src/voice_agent.rs` — one per section, and one for the heading of the owner's
instructions — which a unit test enforces. A bridge that fetches the
profile once per call picks up a change to the owner's setting at its next call, with no change of
its own; **a hosted agent whose prompt and per-tool approval were pasted into its console by hand
must be given the new prompt, and the new approval for `post_reply`, every time the setting
changes** — unless its security settings let a client override its system prompt: the voice page
then hands it the assembled prompt as every call opens (`#272 voice-agent-instructions`), so only
the `post_reply` approval at the vendor is still changed by hand.

**Startup timing.** "It takes a while to start talking" is not actionable; which phase takes the
while is. For each `vibe-talk-v1` call the page records milliseconds since Start for
`session_acquired`, `microphone_ready`, `socket_open`, `provider_ready` (`session_started`),
`greeting_text`, `greeting_audio_received`, and `greeting_audible` (when the first greeting audio
is scheduled to sound), shows the ready and audible times in the connection banner, and posts the
record once to `POST /api/v1/voice-timing` after the greeting — or at hang-up, if the call ended
first. The server accepts only those field names plus `protocol` and `chat`, refuses anything
else with 400 `invalid_timing`, and logs one line such as
`voice_startup protocol=vibe-talk-v1 chat=false session_acquired=40 … greeting_audible=4050
slowest=provider_ready:2480`. Nothing said and no identifier is in it.

**When a start never reaches the voice service** (`#209 voice-socket-open`). The page gives the
voice socket 9 seconds to open. A socket that is refused, closed before it opens, or still not
open at the deadline ends the start at once. The page says "The voice service is not reachable.",
then what happened: the connection was not accepted, or nothing answered within 9 seconds. It
offers **Try again** beside that message, the large control reads "Try again", and both start the
same kind of conversation again, spoken or typed. When a deployment's own socket address names a
host other than the page's, the message says so, since that host's front door may not accept this
page's sign-in. Hanging up while the socket is still connecting is not reported as a failure. A
call that drops after it opened keeps its own wording. The startup record of a start that never
opened adds `socket_failed` (milliseconds since Start), `socket_close_code` (when the browser
reported one) and `socket_timeout` (whether the page's deadline ended it). The log line then ends
`socket_failed=460 socket_close_code=1006 socket_timeout=false`, so a refusal, a socket that hung,
and a reader who hung up are three different lines. The record is posted as soon as the start
fails. At startup the server also warns when `conversation.websocket_url` is an absolute URL on a
host other than `server.public_base_url`'s. A path such as `/ws?…` is joined to the page's own
origin and cannot go wrong that way.

**When the voice service stops answering.** A `vibe-talk-v1` call can stay open, complete every
turn, and even deliver PCM, while the listener hears nothing and sees no words. The page does not
wait for the listener to notice. It calls a turn **silent** when its `turn_complete` arrives, not
`interrupted`, with no assistant transcript text (an empty transcript or none at all) and no
audible PCM (no audio bytes, or only bytes below the threshold). Audible means some sample
reaches a magnitude of 256 (about -42 dBFS). Digital silence is 0 and speech peaks in the
thousands. Audibility is judged on arrival, before the speaker-off switch drops the audio, so
silencing the agent does not look like a dead service. A typed call plays no audio and is judged
by text alone. The page reports each of these, once per call:

| Cause | When |
|---|---|
| `silent_greeting` | the greeting turn is silent: a greeting is supposed to speak, so one is enough |
| `silent_turns` | two consecutive turns are silent. One is not enough: turn detection may close an empty turn for background noise, and a response that only calls a tool may say nothing before the answer follows. Any turn that was heard ends the run, including one the listener interrupted or one that carried an `error` |
| `no_reply` | 15 seconds after the greeting was promised, or after a typed prompt, with no audible PCM, no assistant text and no `turn_complete`. A typed call does not wait for its greeting, so there the greeting is judged as an ordinary turn and is not timed. A prompt typed while a greeting's audio or text is already arriving is held until that greeting's `turn_complete`. Meanwhile the bound restarts with each further piece of the greeting, so it measures the greeting going quiet without completing. Known limitation: a prompt sent before any of the greeting arrives, including one queued before `session_started`, cannot be told apart from it. The greeting's first text disarms that prompt's bound, and the greeting's `turn_complete` is taken as the prompt's |
| `error_frame` | the server sent `error`; the page already shows it in red and now also logs it, without its text. It is the verdict on the turn it arrives in, before or after that turn's audio: the next `turn_complete` is not counted as silent, and the no-reply bound is disarmed, so one failure is logged once. An `error` carries no turn number, so an `error` sent between turns spares the next turn instead |
| `late_text` | the assistant text of a turn arrives after its `turn_complete`, where the page had already said none came (`#649 voice-agent-tools`): the page puts the words in that turn's row in place of "spoken reply — no text received" and files them as the assistant's when the turn is stored. Once a call; the server logs it at INFO as `voice_text_late`. A Hang up while an answer's text may still be on its way (its audio arriving, or a turn heard without text) keeps the socket open up to 4 s after `quit` for it, shows what arrives marked "(text arrived after you hung up)" and files it |
| `audio_without_text` | a turn completes having carried audible audio and no assistant text: the service answered, and its words never arrived (`#330 voice-long-turn-drop`). Its row says "spoken reply — no text received" where the text would have been, "(cut off)" after it when the turn was cut, and the record keeps that line as the page's note, never as the assistant's words. Heard, so not the unresponsive state: the status line stays `live`, and the server logs it at WARN as `voice_text_missing` |

The status line then turns to the `unresponsive` state with "The voice service is not responding."
That notice does not dismiss itself while the condition holds, and nothing is torn down, because
the service may come back. The next audible audio or assistant text restores `live` and says "The
voice service is responding again." Two kinds of turn count neither way. One is an interrupted
turn, unless what it cut short was half a second or more of audio with no sample at the threshold,
since a listener hearing nothing may talk over it. The other is the server's immediate `turn_complete` acknowledging
the page's own `audio_end` before a typed prompt, which is a boundary, not a reply.

Each cause is posted at most once per call to `POST /api/v1/voice-health`, and `recovered` at most
once per reported episode. The body is a closed record, for example
`{"protocol":"vibe-talk-v1","chat":false,"cause":"silent_turns","since_open_ms":21400,"turns":3,
"silent_turns":2,"audio_ms":1000,"peak":0}`. Every field is required. `audio_ms` and `peak` describe
the last silent turn, so "no audio arrived" (`audio_ms=0`) and "silent audio arrived" (`audio_ms>0`,
`peak` under 256) can be told apart without capturing a call. An unknown field, `cause` or
`protocol` is refused with 400 `invalid_health`, not echoed. A body over 1,024 bytes gets 413. Past 30
records a minute across all callers the route answers 429 `voice_health_throttled` and writes
nothing for them except one `voice_health_throttled max_lines=30 window_s=60` line per minute, so
one page cannot flood the log with records. (The access log still notes every request, as it does
for every route.) It logs one line of names and numbers only, WARN for a report and INFO for a
recovery (`voice_text_missing` for `audio_without_text`, at WARN, the rest as below):
`voice_unresponsive protocol=vibe-talk-v1 chat=false cause=silent_turns since_open_ms=21400 turns=3
silent_turns=2 audio_ms=1000 peak=0`.

What this cannot tell you:

- **Why.** Which component failed is outside the protocol.
- **Audio that is loud enough but not speech.** Noise, or speech too quiet to hear, that clears the
  threshold counts as audible.
- **The listener's own output.** The page judges samples, not speakers. A muted device or an
  unplugged headset looks healthy.
- **Whether the listener's speech reached the service.** A spoken turn the service never detects
  produces no frames at all, which looks the same as the listener staying quiet. Only the greeting
  and typed prompts are timed.
- **The hosted vendor's protocol.** It has error frames of its own. This covers `vibe-talk-v1` only.

**How a call ended** (`#268 voice-call-drops`). Calls once ended on their own while the only record
of why was the voice bridge's log, which saw the page say goodbye and could not see what made it.
The page ends a call in exactly two ways: the reader's **Hang up**, and an `error` frame, which the
protocol says ends the server's session. Only these, and the goodbye a reconnect says to the session
it replaces (below), send `audio_end` and `quit`. Everything else that ends a call is the far side or
the network, and the page says which, how far into the
call, and that the reader did not hang up — in red, kept until the reader starts a new call or
dismisses it rather than taken away after twelve seconds like other errors (a driver looks back a
minute later), and in the transcript's seam:

| Ended by | What the page says |
|---|---|
| `hang_up` | "Call ended." and nothing in red |
| `error_frame` | "The voice service reported an error 9 s into the call, and the call has ended: …" with the server's words |
| `server_closed` | "The voice service ended the call 1 min 15 s in — you did not hang up." with the reason the server gave, if any |
| `connection_lost` | "The connection to … failed 22 s into the call: it was cut without a goodbye — by the network, the phone or the voice service, not by Hang up." — a close without a closing handshake (1006), or one after a socket error |
| `suspended` | "Paused — the app was in the background.", as before, with **Resume** |
| `reconnected` | not an end: the voice service lost a turn and asked to reconnect, and the page carried the call on a new session (`#352 voice-reconnect-on-bridge-error`, below). The transcript says so; nothing in red |
| `reconnect_limit` | "The voice service lost a turn again less than a minute after the page reconnected, so the call has ended: …", or "… lost a turn again after the page had reconnected this call 3 times …", with the server's words |
| `reconnect_failed` | "The voice service lost a turn and the page could not reconnect: …", with why |

Each socket of a call that opened is recorded once, when it ends, to `POST /api/v1/voice-end`, for
example `{"protocol":"vibe-talk-v1","chat":false,"ended_by":"connection_lost","close_code":1006,
"since_open_ms":22000,"turns":2}`. A call is one socket unless the page reconnected it: a reconnect
ends a socket, recorded as `reconnected`, and not the call, whose own end is recorded later.
`close_code` is the code the browser reported, 1000–4999, and is absent when the page closed the
socket itself.

`#330 voice-long-turn-drop`. A long spoken answer was cut and the call ended, and this record could
not say why — nor did a call on the hosted vendor's protocol leave one at all. Now every call that
opened is recorded, on either protocol (`"protocol":"elevenlabs"` for the hosted one), and the
record carries what decides between the candidates, each optional so that an older page's record
still reads:

| Field | What it says |
|---|---|
| `visibility` | `visible` or `hidden`: whether the page was in sight at the end |
| `queued_audio_ms` | how much of the assistant's audio was still waiting to be played |
| `last_text_ms`, `last_audio_end_ms`, `last_interrupt_ms` | how long before the end the page last sent a text turn, an `audio_end` and an `interrupt` — a bridge may take either of the last two for a cut — and absent for one it never sent. A hang-up's own goodbye is not counted |
| `close_reason` | the voice SERVICE's own words — its close reason, or its `error` — with the token taken out, folded onto one line and cut to 120 characters; never anything said in the call. For `reconnect_failed` it is instead the page's own account of why no new session came ("its new voice socket did not open within 9 s"), which may quote the server's error. The server refuses one over 123 characters or carrying a control character |
| `reconnects` | `#352`: how many times the page carried this call on a new session before this record, absent when it never did. `since_open_ms` and `turns` stay the whole call's. The server refuses a count over 1000 |
| `speech_holds`, `speech_hold_max_ms`, `speech_hold_capped` | `#512`: how many of the page's own messages this socket held for the owner's speech (see "The page waits for you to stop speaking"), the longest wait, and how many went at the cap with the microphone still loud; absent when none was held. Logged after `reconnects` only when present, so every other line reads as before |

Anything else — an unknown field or `ended_by`, a code out of range, an offset over a day, queued
audio over an hour — is refused with 400 `invalid_end` and logs nothing. It has its own budget of 30
records a minute (429 `voice_end_throttled` past it, announced by one `voice_end_throttled` line a
minute), so it cannot crowd out the health record. It logs one line, INFO for a hang-up and WARN for
anything else, `-` for each field not sent and the service's reason last, quoted, so it cannot pass
for a field: `voice_call_ended protocol=vibe-talk-v1 chat=false ended_by=server_closed
close_code=1011 since_open_ms=95000 turns=4 visibility=visible queued_audio_ms=41000
last_text_ms=2000 last_audio_end_ms=1900 last_interrupt_ms=- reconnects=- close_reason="interrupt
boundary timed out; reconnect"`. A reader of these lines that counts calls counts the lines that
are not `reconnected`. A start that never opened is the startup record's (above), not this.

A socket the page has finished with no longer speaks for any call. Its close can arrive seconds
after the page's `quit` — a server that waits out an interrupt before closing takes that long — and
it used to tear down whatever call the reader had started since. Now it only adds its close code to
the connection details; nothing else it delivers is judged or acted on.

**A lost turn is reconnected, not the end of the call** (`#352 voice-reconnect-on-bridge-error`).
Seen live: the bridge's own barge-in cut the owner's turn, the page relayed two channel messages a
second later, and the bridge echoed the prompt, never started its turn, and ten seconds later sent
`error` "turn 4 never started after an interrupt; reconnect". The call ended there, and nothing said
the two messages were gone. Now, on `vibe-talk-v1` only, an `error` whose words end in "; reconnect"
on a session that has started keeps the call:

* **The old session is let go at once**: the page says goodbye (`audio_end`, `quit`, neither counted
  as the last frames sent), records that socket as `reconnected`, and stops listening to it before
  anything else, so the close a bridge sends straight after its error changes nothing.
* **The call is kept**: the microphone (no second permission prompt), the audio, Mute and Sound, the
  conversation it is filed under, and every channel message still to be read out; a message arriving
  meanwhile waits for the new session. The page asks the server for a fresh session — a new signed
  address, never the old one — and builds the microphone's graph again on its socket.
* **The new session is handed this call's record** where it takes one (see [Resuming on the
  websocket backend](#resuming-on-the-websocket-backend)), and otherwise starts fresh.
* **What the bridge lost goes again, once**, and only a text turn the bridge named as never started
  with nothing of an answer to it arrived — a relayed turn's messages, or a typed message, whose echo
  is not drawn a second time. It goes first, with no microphone segment before it, unless the new
  session greets, in which case it waits for the greeting's `turn_complete` — in a typed call too,
  though a typed call's first session is not waited on, so the greeting is never taken for the
  answer to a turn already sent once. A turn that had
  begun to be answered is never sent again: it may have acted, and its words are kept marked cut off.
  A relayed turn the bridge did not name is said "not read out"; a typed one is left to the reader
  to send again; the page's word on a send card goes again only to a session that took the record,
  which says what the card was. A turn already sent again once is not sent a third time when the
  new session loses it too, however long after the reconnect: the call still reconnects, but the
  relayed turn is said "not read out" and the typed one is left to the reader. Spoken words are
  never sent again as text.
* **It is said**: a **reconnected** line in the transcript says what happened and what the new
  session knows ("…a new session that has seen nothing above this line…" or "…which was sent this
  call's record…"); the line under the call starts "Reconnected after a lost turn:"; the status
  line says "Reconnecting after a lost turn…"; the connection details have the service's words;
  and the stored record has the line as the page's own note, followed by a second note when the
  new session then refuses the record, so a reload says what the live line came to say. There is no red panel and no
  "new conversation" line: the conversation goes on.
* **Bounded**: a second request within a minute of the last reconnect (`RECONNECT_MIN_GAP_MS`), or
  one after three in a call (`RECONNECTS_PER_CALL_MAX`), ends the call as `reconnect_limit`; a
  reconnect that cannot get a working session — the server refuses one, its socket is refused or
  does not open in 9 seconds, or its session errs or closes before it starts — ends it as
  `reconnect_failed`. A close while the page is in the background is still a suspension. A reconnect
  waits at most 3 seconds (`RECONNECT_RECORDS_WAIT_MS`) for the call's turns to reach the server
  before it reads the record it hands over. Hang up during a reconnect opens nothing more.
* **Nothing else reconnects**: not a hang-up, a drop, any other error, an error before the session
  started, nor the hosted vendor's protocol. A server's close whose reason ends "; reconnect" (code
  1011, "interrupt boundary timed out; reconnect") is the same family and is left for a follow-up.
  It does happen with the page in the background: the call and its microphone are already live.

The hosted voice provider can impose its own maximum conversation duration. A close with
`Max call duration exceeded` is that account/agent setting, even with WebSocket code 1000;
it is not a client keep-alive timeout. Adjust Max conversation duration in the ElevenLabs agent's
Advanced settings if longer calls are needed. The app records the provider's close reason.

A healthy call does not end itself. Nothing the page times — the 9-second open deadline (which only
applies to a socket that has not opened), the spoken yes's settle window, the hold below and its
cap, the microphone's hand-off, the card's countdown, the no-reply bound — closes a call or sends
`quit`; the page suite fires every one of them on a working call to hold it to that. None did before
this change either: that test is a guard, and its control makes one timer hang up to show it would
see it.

The page also stopped two things it did to the bridge mid-call. **The microphone waits across the
greeting's end** as it does across every other turn's (`VOICE_CAPTURE_RESUME_MS`): PCM a few
milliseconds after a `turn_complete` was measured to close the whole session, and only the greeting
had been exempt. And **a text turn waits for an open spoken turn**: the page's notices, a relayed
message, or a message typed into a spoken call used to close the microphone's segment at once, even
while the owner was speaking or the assistant answering. That left two `turn_complete`s in flight;
the page took the turn's for the segment's, sent its prompt into a turn still running, then took
the segment's for the prompt's and opened the microphone over the answer. Now the text waits until
anything of a spoken turn that has arrived — the owner's words, the assistant's, its audio — is
closed by that turn's `turn_complete`, and then for the hand-off after it (`VOICE_CAPTURE_RESUME_MS`,
the wait the microphone keeps), and only then sends `audio_end`; a message typed inside a hand-off
waits out the rest of it too. A turn that sends nothing for 8 seconds without completing
(`SPOKEN_TURN_HOLD_MS`) is let go, as before, and so is a turn that keeps sending without ever
completing — a trickle of hypotheses of background speech, a bridge that never sends the turn's
`turn_complete` — 30 seconds after the hold began however often its frames came
(`SPOKEN_TURN_HOLD_CAP_MS`). The connection details say which let it go. A relayed channel message
waits in the relay's own queue rather than among the text turns, and is held to the same two
bounds on the owner's own open turn, counted from that turn's last frame and from when the message
began waiting on it.

**Who wants it said decides whether it may cut an answer** (`#330 voice-long-turn-drop`). The owner
asked for a summary of the night's messages; after a short filler line the agent spoke a long
answer that never appeared as text, and the call ended midway. The likeliest cause was this page's:
a relayed channel message, held 30 seconds behind the answer by the cap above, then went out as an
`audio_end`, which a bridge takes for an interrupt — dropping the rest of the answer's audio and
its text, and closing the call when the backend is slow to confirm the cut. An answer longer than
30 seconds is ordinary, so:

* **A relayed message, or the page's own word on a yes, never cuts an answer.** It waits for the
  answer's `turn_complete` and then for its audio to finish playing, plus 600 ms
  (`ANSWER_PLAYED_GRACE_MS`) for the owner to answer the answer first. The cap does not end that
  wait while the answer is still arriving; only a turn that has gone quiet — nothing arriving and
  nothing left to play, a stalled turn rather than an answer — is let go: after 8 seconds for the
  page's word on a yes, which the agent that said "One moment." is waiting for, and after 25 seconds
  (`RELAY_STALLED_ANSWER_MS`) for a relayed message, which nobody is waiting for, so that a tool call
  in the middle of an answer (a voice runtime gives one fifteen seconds) is not cut by it. The same
  25 seconds hold before an answer's first word: once the owner's words have arrived as a final
  transcript he has finished, and an agent that answers with a tool call and no filler line sends
  nothing until the call returns, so the message waits for the answer, timed from his last word,
  and the status line says it will be read out when the answer ends. Held by the owner's own open
  turn while he is still speaking — none of his latest words final yet — a relayed message goes at
  the 8- and 30-second bounds above, and the status line says it will be read out when he finishes
  speaking; final words that keep on coming with no answer are held to the 30-second bound too.
* **A message the owner types while the assistant is speaking cuts the answer at once**, with the
  protocol's own `interrupt`, never a silent `audio_end`: playback stops, late audio of the cut turn
  is not played, the transcript draws an **answer cut off** line, the status line says "You cut the
  answer short to send your message.", and the message goes once the interrupted turn's
  `turn_complete` has come and the segment has closed. Typed during the owner's own spoken turn,
  nothing is cut: it waits as before.
* **A cut answer keeps its words.** Whatever of it had arrived stays on screen and in the record
  with "(cut off)" after it — cut by the reader's message, by a `turn_complete` that says
  `interrupted`, or by the call ending under it.
* **An answer is written down as it is said.** A spoken turn is stored when it ends, so a phone
  that killed the installed app mid-answer took the answer with it. Every turn still being said is
  now copied to the device's storage every 3 seconds (`UNSETTLED_SAVE_MS`) and at once when the
  page is hidden or unloaded; a turn that ends takes its copy away. The next time the app opens, a
  copy whose page has not rewritten it for 15 seconds (`UNSETTLED_ABANDONED_MS`) is filed in the
  conversation it was said in, marked "(cut off — the app closed before this turn ended)", before
  the record is read back. One page never files another live page's copy, nor its own.

### Repeatable live relay check

`scripts/live-relay-check.py` is the opt-in live check of channel messages relayed into a call
(`#354 live-relay-check`) against any `vibe-talk-v1` bridge — the protocol above. The page suite and
the loopback walks prove the page against fakes; what a real bridge does with a relayed prompt, and
with an interrupt followed by a relay, is only seen on a real call. It needs a live bridge, may
consume provider time, and is never part of an automated suite:

```bash
cargo build --release --locked          # the page is compiled into the binary it tests
scripts/live-relay-check.py --bridge 'wss://voice.example.test/session'
```

`--bridge` is required: a `ws://` or `wss://` address, or `fake`. There is no default, and an
address that asks for agent tools (`tools=`) is refused, so a test call can never read or post in a
real chat. Run it only against a bridge nobody else is in a call on: it makes at most `--max-calls`
calls (3), one at a time, each hung up within `--call-budget` (110 s). Everything it starts listens
on loopback, and it stops only the processes it started.

It runs the binary under test (`--binary`, by default this checkout's `target/release/vibe-talk`) on
a free loopback port with a generated config: a fake chat API speaking the Discord REST protocol,
which refuses every post and pushes each new message to `POST /api/v1/live/events` as an adapter
does; the websocket backend at the page's own `/ws`; and a loopback front that sends `/ws` to the
bridge, rewritten to the bridge's own path and host. Headless Chromium signs in on its fake
microphone with channel A in view, B watched and C taken off the list, sets Arriving messages
during a call to read in full, and makes three calls:

* **Call 1**: (a) a message in A while idle, (b) one in B, (d) one in C, the negative control. Then
  the bridge's own voice is asked to say a story request, and its audio is kept.
* **Call 2**: the browser plays that audio as its microphone and asks for a long answer out loud;
  (c) arrives in B 8 s into the answer and (e) in A 4 s later (`--mid-answer-delay`,
  `--second-delivery-gap`). `--long-turn typed` asks by typing instead, and says so in the verdict.
* **Call 3**, (f) interrupt then relay: the microphone says the request and then, `--barge-in-gap-s`
  (5 s) after it ends, its first `--barge-in-s` (1 s) again, so the bridge's barge-in cuts the answer.
  A message arrives in B `--interrupt-relay-delay` (1 s) after the interrupted turn. A bridge can lose
  the next turn here and send an `error` asking the client to reconnect. A longer delay measures
  whether a settle after an interrupt avoids that.

Each case is judged over the whole run's frames, and its verdict says where the evidence points
(page, server, bridge or agent, harness):

| Case | PASS |
|---|---|
| a, b, c, e | relayed exactly once in its call and never again, and read out by the agent in one turn after the relay; or not relayed, with a notice naming its channel. (c, e) also nothing cut into the long answer |
| d | never relayed, and never said |
| f | read out exactly once: directly, or after the bridge lost the turn, on the new session the page reconnected to — the call still live, the page saying it reconnected, and the server holding the `reconnected` record of the replaced socket. A second lost turn within the minute may end the call, if the page says the message was not read out |

FAIL is a silent drop, a second relay or read-out, a relay in a later call, a cut into the long
answer, or for (f) a call that ended at the bridge's error. A lost turn is put down to the bridge on
every verdict, PASS included. ERROR is a case the harness could not test (the push refused, no
spoken request heard, no interrupt to relay after, the call budget spent). The exit code is 0 when
all pass, 1 on a FAIL, 2 on an ERROR.

`--replay` turns on the server's replay and the page's Resuming switch, so a reconnected session
that lists `replay` is handed the call's record; the run waits for the server's startup ask of the
bridge to say yes. Without it the reconnected session starts fresh, as on a bridge that lists no
`replay`.

Each run keeps `debug/live-relay-check/<UTC>-<binary>/`: `results.json`, `frames.jsonl` (every frame
the page sent, in full, and every frame it received; binary frames as sizes), the server's log and
screenshots. The frames and the generated config and tokens are private to the user (0600), because
the frames hold the prompts the page sent.

`--bridge fake` runs the whole check against an in-process stand-in with no network: it greets,
takes loud microphone audio for a spoken request, cuts an answer on a barge-in, and echoes and
answers prompts. `--fake-fault` makes it misbehave, to check the verdicts: `ignore-relay` answers a
relay without reading it; `story-says-markers` says every marker in its story;
`never-start-after-interrupt` echoes the first prompt after a cut answer, never answers it, and after
`--fake-watchdog-s` (2 s) sends "turn N never started after an interrupt; reconnect";
`never-start-twice` also loses the reconnected session's first prompt. `--self-test` checks the
verdict logic alone on synthetic frame logs, with no browser, server or bridge, and runs in the
ordinary `make validate` (`make -C vibe-talk live-relay-check-self-test`). `make -C vibe-talk live-relay-check BRIDGE=…` builds the release binary
and runs the check; `LIVE_RELAY_ARGS` passes it more options.

## Signed conversation URLs

Turning on **Enable Authentication** on an ElevenLabs agent closes the public `talk-to` link. From
then on a conversation can only be started from a **signed URL**, minted from ElevenLabs' API with
an account key and good for about fifteen minutes. `GET /api/v1/signed-url` does that minting, and
the app is a plain page — no build step, no CDN, no vendor bundle — that fetches one and opens the
conversation over a WebSocket.

**Failures are shown in the page, not in the console.** This route answers with a real taxonomy —
`503 elevenlabs_not_configured` names the exact setting that is unset, `502 elevenlabs_error`
carries the vendor's status and message, including things only the vendor knows, such as an API
key that lacks the `convai_write` permission — and the app renders that sentence verbatim in an
alert panel. Nobody should have to open dev tools to learn a key is missing a scope. The page
redacts its own stored token before displaying anything, so an error body that echoes the request
back cannot put a credential on screen; `tests/js/voice_page.test.mjs` asserts both. Saving the
token changes the **button** — "Saving…", then "Saved ✓" — and the line beneath states what is
stored right now, because a success banner over an unchanged button leaves it ambiguous whether
the click even registered.

```jsonc
// GET /api/v1/signed-url, with the WRITE-scope bearer token
{
  "signed_url": "wss://api.elevenlabs.io/v1/convai/conversation?agent_id=…&token=…",
  "agent_id": "agent_…",
  "valid_for_seconds": 900
}
```

Four things about it are deliberate.

**It needs the WRITE scope**, even though it reads nothing. What it hands back is a working
conversation with your agent, and that agent has a credential of its own: if you gave it the write
token, then whoever holds a signed URL can ask it to post in your name. The gate on this route has
to be at least as strong as the strongest thing the conversation can do. An unauthenticated
`/signed-url` would be strictly worse than the public link that enabling authentication just
closed.

**The account API key never leaves the server.** It travels to ElevenLabs in an `xi-api-key`
*header*, never in a URL, and every error built from an ElevenLabs response body is redacted
first — an upstream is free to quote a credential back in its own error text, and that text ends up
in a log and in an API response. There is a test that asserts the key appears in no response body
on any path this route can take, including the vendor-rejection path.

**There is no unsigned fallback.** Three failures are distinguished, because they have three
different fixes:

| What happened | Status | `error` |
|---|---|---|
| `elevenlabs.api_key` or `elevenlabs.agent_id` is not set | `503` | `elevenlabs_not_configured`, naming the setting |
| read-aloud has neither `elevenlabs.voice_id` nor `elevenlabs.agent_id` | `503` | `elevenlabs_not_configured`, naming both — either one fixes it |
| the message to be read aloud has no text | `422` | `nothing_to_read`; no vendor call is made, so nothing is billed |
| ElevenLabs refused us, or is unreachable | `502` | `elevenlabs_error`, carrying the vendor status |
| The caller has no token, or only the read token | `401` / `403` | `unauthenticated` / `forbidden` |

**The answer is `no-store`.** The minted URL is itself a bearer credential for the next fifteen
minutes.

The app expects the agent's output audio format to be **PCM** (`pcm_16000` is the
default). It reads the format out of the conversation's initiation metadata and says so plainly if
it is something it cannot decode, rather than playing noise.

### The status line is a message, not a fixture

It used to be a permanent grid row at the top of the dock: a strip of a phone screen held on every
frame, for a line that is blank most of the time. The governing rule of the layout is that the
majority of the space belongs to content, and a row reserved for something that is usually not
there is the clearest possible violation of it.

It now ships hidden, appears when there is something to say, and takes itself away after six
seconds — or immediately, if you tap its dismiss control. **Dismissal is a hide, not an erase**:
what was last said stays readable to anything that asks.

**It is an overlay, and that is the one exception to this page's "nothing is positioned" rule.** A
row that appears and disappears resizes `#scroll-area`, and resizing the scrolling element moves
the transcript under the reader's thumb — the exact defect `#47 scrollback-stability` exists to
remove. Floating it costs no reflow. The CSS says so, at length, so it does not get "cleaned up".

**A message that goes away can hide something nobody saw**, so nothing that must survive is kept
only here: a failure is in the `#error` panel until it is fixed, a close code is in the connection
detail on the settings screen, a conversation boundary is a seam in the transcript, and live /
muted / idle is carried by the controls themselves. What is left on the strip is a thing that was
true a moment ago.

Two things moved out of it rather than away:

- **The channel's own summary** — how much is loaded, and whether that is all of it — is now an
  entry at the head of the channel view, in the same seam idiom the transcript uses for a
  conversation boundary. It is a standing fact about what you are looking at, and it scrolls off as
  you read rather than expiring after six seconds.
- **The "paste your token" instruction** is in the sign-in screen's own body. Firing a toast at
  page load to say it was a message over the screen that was already asking.

`02-idle` is the screenshot that proves the issue is fixed: the idle phone, at rest, with nothing
holding a strip. `08-clear-armed` is its positive control — the same page with something to say,
saying it — because a page that had simply deleted the line would satisfy the first alone.

### The messages you have not dealt with yet

`#50 todo-view`. A long backlog of assistant messages is a to-do list in practice: some want a
reply, some only want reading, and nothing on this page could tell them apart. **To do** is a
sub-toggle of the channel view — the same list filtered, not a third tab — and it reads a
different route rather than filtering the rows already on screen, so there is one definition of
"dealt with" and it lives on the server.

**Done/archive is OURS, and this is the screen that has to say so.** `#61 unread-status` settled the
direct Discord case: a bot has no ack to send and no read-state field to read. Marking something
dealt with here does **not** mark it read in the source service, and reading it there does **not**
clear it here. A deployment whose provider bridge explicitly supports upstream read marks gets a
separate **Mark read in** *the service* action, under each message's **⋯** menu; it moves that
service's own read marker and never changes Done/archive state.

**The store is single-tenant.** Every mark is yours, with no column saying whose. Sharing
one deployment between two people would silently merge their inboxes; that is not a
configuration this decision survives, and it would have to be revisited rather than worked around.

Three acts, each reachable from a control:

- **Done**, on the row. One message, and the answer names it, which is what makes the undo exact.
- **Clear the backlog**, above the list. Bulk and destructive, so it says how many it is about to
  take, takes two taps — the same armed idiom the dock's Clear control uses — and lapses back to
  safe after a few seconds. It sends `{through: <newest id>, limit: <the window it read with>}`
  and the **boundary is included**: the row you gave up on is part of what you gave up on, and
  that is tested at the boundary. The `limit` is not decoration: the server resolves `through`
  against a window of its own, so a boundary sent without one is resolved against the server's
  default and clears messages that were never displayed. Clearing work you never saw is the
  worst failure this view has, so the window the list was READ with rides along with the act.
- **Undo**, as a chip, carrying the exact set the server said it cleared. Not "the last N", which
  is a different set by the time it is pressed. A bulk clear that also claimed messages you had
  dealt with *earlier* would resurrect them on undo, so the server reports only what it really
  changed.

**The channel does not stop while you work through it.** A message can arrive on the live stream
or come in on the 45-second poll while the filter is on, and it is by definition not dealt with —
so it is one more thing to do, and everything that *describes* the list moves with it in the same
moment the row appears: the head of the list, the count on **Clear the backlog**, and the Newest
chip when the row landed off screen. A view that drew the row while its own head still said
"nothing left to deal with" would be worse than one that missed it — a false statement with the
counter-example visible directly beneath it — and a bulk control that undercounted would clear
more than it offered to.

Two consequences worth stating. The walk back is **not** offered over a filtered list: the cursor
belongs to the unfiltered channel, and stepping back with it would prepend messages you have
already dealt with above ones you have not. And the head of the list says "**3 of 4**" rather than
"3 messages", for the same reason `#62 message-count-accuracy` exists — the second reads as the
size of the channel.

**What is not here yet**, said plainly rather than left to be discovered:

- **The gesture layer.** `#50` asks for a swipe to dismiss and a press-and-hold to declare
  bankruptcy. Disambiguating horizontal from vertical intent on the one list this page scrolls is
  a change of its own; the acts land first, each reachable by a control a keyboard can also get
  to, so a gesture becomes a second way in rather than the only way.
- **Detecting a reply.** `#50` also wants a message to leave the list when it is answered through
  Discord's reply affordance. That is *derived* state and it needs a reply reference on the
  server's `Message`, which is a wire-format change touching every struct literal that builds one.
  Until it lands, "dealt with" here is always **declared** — which is also why nothing yet has to
  decide what happens when derived and declared disagree.

### Show read, Fold read, Hide read

`#221 read-modes`. The button beside Pace names what the list does with messages already read —
archived (Done), your own words, and placeholders read automatically — and each tap moves it on.
Each mode has its own icon and is named in full beside it — on a desk's one-row dock in two short
lines, so the row stays one row — and the tooltip says what the mode does and what a tap moves to:

- **Show read** (the default): every message, the read ones greyed.
- **Fold read**: each run of two or more read rows becomes one line, `… 12 read messages …`,
  counting messages rather than rows, and a tap on the line opens that run. A thread's first
  message and the newest message in the list stay in view however read they are: the first says
  what the thread is about, the newest is where the conversation stands. A run grows, shrinks or
  splits as messages are dealt with or put back, here or elsewhere, without moving the message you
  are reading; a search or Links opens every run while it is choosing rows; the Pinned list is never
  collapsed, nor are replies you have gathered under their message; and a jump to a message inside
  a run opens it.
- **Hide read**: read messages are left out, the queue it always was.

What counts as read is one rule for every mode, so Fold read collapses exactly what Hide read
hides. System messages are neither, though (`#3469 system-messages-page`; see "System messages"
below): this server's own infrastructure carries no read state, so a shown system row isn't dimmed,
Fold read leaves it standing between the runs around it, while no unread
count, key or autoplay sweep wants it either. On Main, a message whose thread holds unread replies, or new ones the page has not loaded, is
kept by both, as though it were unread itself (`#222 unread-replies`; see "A message's replies can be gathered under it" above). The mode is kept with the rest of the UI state; a record written before the modes, which
says only whether Hide read was on, is read as Hide read or Show read.

`#432 read-mode-unify`. **Fold read was called Collapse read**: "collapse" is now only the long message
held to a few lines (the `;` and `:` keys and the Expand all and Collapse all chips), "fold" the run lines.
A record saying Collapse read opens in Fold read. **`h` is the read mode's key**, the button's own act, so
the key, the button's words and the list are one state; it says the mode on the status line ("Fold read:
read runs folded."). The owner had pressed `:` for it: that key steps the long messages, whose notice said
"Expanded unread, collapsed read" and now says "Long messages: …". And **the read mode reaches the
Threads view's cards** (see "The thread list" below): Hide read leaves read threads out, Fold read folds
runs of them into "… 3 read threads …".

`make -C vibe-talk read-modes-browser` enters a thread with a 45-message read run in each mode in a
real Chromium at 412x915 and 1280x800, against a loopback fake API, and checks where the first unread
message lands and that the run's line is a 44px target a real tap opens. It then picks Main under Hide
read, where the read question is kept by its four unread replies and says **4 unread** beside **52
replies**, on one line and in the accent, and a real tap on that count opens the thread at the first
of them. Pass `SCREENSHOTS=/tmp/shots` to keep a PNG of each step.

### A folded message's header is one line

`#377 compact-collapsed-rows`. On a phone, and wherever a list is narrower than about 32rem (the two
columns of a smaller desk window), a folded message's header is one line: the author's name, the time,
**Thread(N)** and **⋯**. **Reply** and **Done** (or **Unarchive**, or **Not noise**) belong to a message
you have opened, and appear when it is. A swipe still marks a folded message Done. From the keyboard,
Enter opens the selected message, and `r` and `e` press its Reply and Done whether it is open or not. A
list wide enough for everything keeps every control on every row.

On every row, a name too long for the line is cut to a prefix and an ellipsis rather than pushing the
controls onto another line; a pointer resting on it shows the whole name, and so does the details sheet
a press-and-hold opens. The controls stay together at the right: where they do not fit beside the name
and the time, they move to the line under them as one, so Done is never left on a line of its own.
**Thread(N)** is a button of that line, the height and type size of Reply beside it, in its thread's
colour.

`make compact-rows-browser` checks this in Chromium at 393x852 and 1280x800, in one column and in two,
and at 1024x768 in two. `SCREENSHOTS=dir` keeps a PNG of each state and `REPORT=1` prints every header
it measures.

### A folded message says how much it is hiding

`#244 elision-word-count`. A long message arrives folded to its first three lines, and those lines
alone do not say whether it is barely over the fold or a wall. So the line under them says how many
words the fold keeps back: `(~240 more words)`. Opening the message takes the line away; folding it
again brings it back. It is under the message text in the transcript and in the channel, on a row
combined from several messages, and on a body the server
rendered, where the words counted are the ones on the screen (a link counts as its text, never as its
address).

The number is a **floor**, and the `~` says it is an estimate. The fold is a three-line CSS clamp, so
where the cut falls depends on the row's width, the text size and the browser's line breaking; asking
the layout engine row by row would put a forced layout per long message back into every redraw. So
the page works the count out once, when the row is built, from the text alone — for **every width a
line can be**, twenty classes from a narrow phone at the largest text size to a wide desk — and the
line under the text, a CSS size container as wide as the text and at its size, shows the label for the
class the row is drawn in: a phone, a desk's column, one of two columns, a reply's inset, the reader's
text size. Each count is taken at the widest line of its class with every character at the narrow end
of the common interface fonts, so it can say fewer words than are hidden and never more; under ten it
says nothing at all. Rounded down: exact under twenty, then to five, ten and a hundred. The first
version used a phone's line everywhere, and on a desk said words were hidden under a message three
desk lines held whole.

**Text poor in spaces is counted in characters.** Chinese or Japanese has no spaces to count words
by, and a long bare address is one word, so a clamp hiding most of either would have hidden "no
words". Where what is hidden runs to more than twelve characters a word, the line says
`(~400 more characters)` instead (and nothing under sixty). On a row with a rich header (`#242
rich-headers`) the words the header restates are counted out while it shows them, and back in with the
switch off.

**Not everything in a message is prose, and the count follows what the clamp does with each block.**
A **table** scrolls sideways in a box of its own, and the clamp counts no line inside such a box: it
draws the table whole and goes on counting lines under it. So a table counts as shown, every word of
it, when it starts inside the three lines, and as hidden when it starts below them; a message that is
only a table says nothing. (Counted a line per cell, the first version said `(~95 more words)` under a
table with every word on the screen.) A **code block** is counted in lines of its own — blank ones
too — in code's monospaced face at its smaller size, and where the clamp's last line is one of them the
block's padding shows the top of its next line, which counts as shown. A **list** is a line per item,
however short. A message holding anything the count has no rule for gets **no label at all**, rather
than one worked out from a guess; every element the server's sanitizer sends has a rule, and the page
suite holds the two lists together. (An image never reaches the count: the server sends it as a link.)

`tests/elision_browser.py` (DAG step `elision-browser`) holds every label to what the clamp really
hides, found by the rects of the characters in Chromium, in seven layouts: phones at 360 and 412 pixels,
412 at 80% and 150% text, a 1280 desk, the widest reading column, and two columns — prose, Chinese, an
address, a rich header's row, a table alone, a table over prose, a code block and a list of short
items.

### A long message can be read as a summary of itself

`#49 cached-summaries` landed as a **server half with no caller**: the endpoint answered, the store
cached, the policy-versioned key invalidated correctly, a startup sweep collected what a changed
policy orphaned — and nothing on any screen ever asked for a summary. A cache nobody spends is a
cost with no benefit.

**Summaries** is a chip over the channel list, beside "Collapse all", and it is a **mode** rather
than a per-row control. Collapsing to a prefix stays the default and costs nothing; a reader who
turns the mode on sees each folded row's opening three lines replaced by one line about the
message, with the message itself still one tap away behind **More**.

Four properties, all of them about cost rather than about appearance, and all of them tested:

- **"Long enough to summarise" is `COLLAPSE_OVER_CHARS`** — the same sentence `#47
  scrollback-stability` folds by, in the same function. A short message has no fold control and is
  never sent anywhere. A second threshold here would be a second definition of short, and the two
  would drift.
- **One request per message, ever.** The record is written BEFORE the await, not in the response
  handler, so a hundred scroll events over one row cost one request even while the first answer is
  still in flight — which is the case that matters, because a phone on a slow connection is where
  the events pile up. That is tested against a fixture whose answers are HELD, not merely against
  one that replies instantly: with an immediate reply, a record written on completion looks
  exactly like a record written before the request. The forty-five-second background poll, which
  replaces every row on screen, also buys nothing a second time.
- **Only what you are looking at.** Rows are asked about as they come near the viewport, so
  nothing is spent on messages nobody scrolls to. And when the server answers that it has **no
  summariser configured at all**, the page stops asking entirely: that is a fact about the
  deployment, not about the row, and one request settles it for the whole view rather than one
  per row — each of which carries a Discord window fetch behind it.
- **The page names the summariser it actually got**, quoting the server's own answer at the head
  of the view. Showing a model's paraphrase of somebody else's message without saying where it
  came from would be claiming a reading the reader cannot check. `web/voice.js` contains no
  summariser name of its own, which is asserted, because a constant here would outlive the
  deployment it described.

Two answers are deliberately different. `below_threshold` is the **server's** own, stricter
threshold saying the message is short enough to read as it is: settled, never asked again, the row
keeps its opening lines, and it is **not** drawn as a failure. Anything else without usable text
is a **failure**, and a failure is now visible: the row keeps the message — that is the one thing
the reader still has — and is tinted **red**, with the words `summary failed` where the summary
would have been and the reason on the row itself. The words matter as much as the colour, because
a colour is not reachable by a screen reader.

Red means "a summary was attempted for this row and it failed", whatever the reason — including a
server with no ElevenLabs credentials, which is a failure the reader is entitled to see rather
than a quiet sentence they will scroll past. Rows that were never asked about stay plain. Fifty
failures produce **one** status message with a count, not fifty; the sticky error panel is not
raised for a summary failure at all, because taking the channel away is a worse outcome than a red
row; and the deployment-level reason is stated once above the list, where a permanent fact belongs
rather than in a strip that fades after six seconds. Leaving the mode and re-entering it retries
an ordinary failure, because a failure is not a verdict — but it does not re-fire one doomed
request per row at a server that has already said it has no summariser.

Entering the mode changes the height of every row on screen at once and adds a sentence above the
list, which is the mutation browser scroll anchoring does not cover. It goes through the anchor
helper `#47` built, and the page suite proves it with a negative control built from a copy of
`web/voice.js` with that call removed.

### The channel view walks back, one server-cursored step at a time

`GET /api/v1/channels/{id}/page` landed with **#53 stepped-retrieval** and had **no web caller at
all**: the page read `/messages`, which is a window, so the oldest message on screen was simply the
end of what this interface could ever show — with nothing on the screen saying so.

The channel read now uses the cursored route. Reaching the top of the list takes the next step by
itself, which is the gesture people already have — except while a search, Links or whose messages is
on, where the button is the only way back (see [Searching further back](#searching-further-back));
**Older messages**, above the list, is the same
action as a control — it is what *says* more exists, what a keyboard can reach, and what reports a
step in flight. It is absent once the walk has reached the beginning, following the same rule Hang
up does.

Older messages arrive **above** the viewport, which is exactly the mutation a browser's own scroll
anchoring does not cover — the same case as collapsing a message the reader has already scrolled
past. It therefore goes through the anchor helper `#47 scrollback-stability` built, not a second
mechanism beside it.

Two things this makes possible that were not:

- **A re-read no longer discards the walk.** The newest page replaces only what it covers; rows
  older than it survive when the server says `has_more`, and are dropped when it says the page *is*
  the whole channel. Without that, a background poll would delete the history out from under
  somebody reading it, every forty-five seconds.
- **The count can finally be true.** `#62 message-count-accuracy` says a number is the channel's
  own only when the server reports the set is complete. Walking back to the beginning is the first
  way this page has ever been able to reach that state, and the summary then says
  "13 messages from lead team" instead of "the most recent messages".

Snowflakes are compared as **strings**, length first. A Discord id is nineteen digits, `Number()`
rounds it, and two adjacent ids come out as the same float — an ordering test written with `<` on
numbers quietly answers false for a list that is perfectly ordered.

The throwaway server the screenshot harness starts sets `discord.max_fetch_limit = 8` on purpose:
`--fake-discord` seeds about a dozen messages, so at the default ceiling the channel arrives in one
read and none of this is exercised by any picture.

### The transcript walks back the same way the channel does

`#48 transcript-storage` made the record of a call **durable**, and `#128 transcript-history` is
what finally lets you read it. Before it, reopening the page restored the last conversation and
stopped there: everything older was on the server, in SQLite, and unreachable from the only
interface that has it.

The restore is now a **bounded suffix of the whole record**, oldest-first within each call, and
**Earlier turns** above the list takes the next step — the same control, the same automatic step
on reaching the top, and the same anchored prepend as the channel. There was no reason for two
mechanisms, and two would have drifted.

The cursor is a **row value** over `(at_ms, conversation_id, seq)`, not a timestamp. Two calls can
have turns at the same millisecond — a restored one and a live one, or two devices — and a cursor
that compares only the clock either loses a turn at the boundary or repeats one. The server asks
for one more row than it means to return, which is how `has_more` is answered without a second
count query.

Where a call ends and the next begins is drawn as a **seam**, because an unbroken list of turns is
itself a claim that it is all one conversation, and across a walk back through weeks of calls that
claim is false more often than it is true.

### How message text is drawn

`#217 markdown-blocks`. A message is drawn the way the chat service's own client draws it: a `- `
list has round bullets with each item's text hanging clear of them, a continuation line stays
inside its item, a blank line is a gap between paragraphs, a heading is a little larger than the
text, a table is a table, and code is set apart. The page used to render Markdown itself, one block
per line, and drew lists as literal dashes and ran paragraphs together; it renders nothing now.

**The server renders every body**, on the routes the page reads — the timeline, the to-do list, the
live stream, a post's answer and the pins — and sends it beside the text as `content_html`:

1. The provider's own syntax is turned into Markdown first. Every provider's mention, `<@id>` or
   `<#id>`, becomes a chip showing the id, or, for a user the provider named
   (`#318 slack-mention-names`), `@` and the person's name; a `<https://…|label>` link from Google Chat or Slack
   becomes a link named by its label — or, when the label is the address itself, a link whose
   text is its address — except inside code, where it is shown as written.
2. [comrak](https://github.com/kivikakk/comrak) parses GitHub-flavoured Markdown — tables,
   strikethrough, task lists, and bare `https://…` and `www.…` addresses as links. Only a blank
   line starts a paragraph, and a **single newline is a space** (standard Markdown's soft break):
   the lines of a paragraph are joined and the screen wraps them. A line of `---` under a sentence
   is a rule, not a heading. See "Single newlines" below.
3. On Google Chat and Slack, where `*a*` means bold, an asterisk emphasis is drawn bold; `_a_` stays
   italic and `**a**` is bold everywhere. Neither service has a double-underscore bold, so there
   `__init__.py` is the file it names; on Discord it reads as CommonMark reads it, with "init" in
   bold, and backticks keep it literal anywhere. That is the provider's `markup` setting
   ([Configuration](#configuration)): a Slack provider is always Slack's, and a Discord-protocol
   bridge says `markup = "google-chat"` when it serves Google Chat.
4. **A list is nested the way its writer indented it** (`#237 nested-lists`). CommonMark nests a
   line only when it is indented as far as the item's text — three columns under `1. `, four under
   `10. ` — while chat indents a level by two spaces, one, or a tab, whatever the marker. A list, an
   item, a fenced code block or a quote written further in than the item above it is drawn under
   that item, with the numbers it was written with; a numbered item that counts on from the one
   above it, ` 9.` under `8.`, stays beside it. Two shapes are drawn as the service draws them. On
   Google Chat and Slack, a line of prose at the left margin straight after an item starts a new
   paragraph, where CommonMark would run it into the item — when it reads as a line of its own. A
   line that starts in lower case, that a code span, emphasis or a link runs on to, or that follows
   a line of 60 characters or more stopping mid-sentence is the rest of an item an editor wrapped,
   and stays in it, unless it ends in a colon; and no line is set apart where that would change any
   other block, such as the next `2.` of a numbered list, or any character the message shows, such
   as a pair of backticks. On Google Chat, which has no numbered
   lists — `1. Goal` is a line of text there, and the bullets after it a list indented beneath it —
   bullets at the margin on the line straight after a numbered item are that item's, and so are a
   heading line after them and the bullets under it, `In review:`, so every bullet of such an
   outline is drawn at one indent. A marker CommonMark has already read as part of an item's text,
   such as `    1. c` four columns in under `  1. b`, stays that text.
5. An image is drawn as a link to it, so no phone fetches it from wherever the message pointed. A
   link to anything but a well-formed `http` or `https` address is drawn as its text with the
   address after it, so the reader still sees what the message pointed at.
6. A link whose text is its own address — a bare address, `<https://…>`, or a chat service's
   address labelled with itself — is drawn with a **short label** when it is a GitHub page that has
   one (`#227 github-link-abbrev`): `widgets#123` for a pull request, an issue or a discussion,
   `widgets#123 (comment)` for a comment in one, `widgets@4f21ab0` for a commit,
   `widgets@v1.0...v1.1` for a comparison, `widgets@v1.2.0` for a release, `widgets run 123456`
   for a run of Actions and `widgets:render.rs#L10` for lines of a file. A `README.md`, in any
   case, is named by its folder instead (`#620 link-url-chip`): `vibe-talk/README.md`, or
   `widgets/README.md` at the repository's root, since every README's own name is the same. A
   folder is named only at `main`, `master` or a whole commit id: under a branch such as
   `user/topic` the address cannot say whether `topic` is the folder or the end of the branch's
   name, and the README is `widgets:README.md`. The repository's owner is left out. The link still goes to the same address, and a pointer resting on the label shows it.
   A link its writer named keeps its name, code is never relabelled, and any other address — other
   hosts, and GitHub pages with no short form — is drawn as written. So is any address a browser
   would open somewhere other than its label says: one whose path holds a `.` or `..` segment
   (spelled with `%2e` or not), a backslash or a control character, and one under a word of
   GitHub's own that no account may take, such as an organisation's `/orgs/NAME/discussions/3`.
   Copy text still has the address as it was written. A voice says the same page in words —
   *"widgets pull request 123"* — only where the page shows a label, and any other address by its
   host, *"a link on example.com"* (`#187 speakable-ids-urls`). The rules are a table in
   `src/link_labels.rs`, where another host can be added.
7. **A fenced code block that names its language is highlighted** (`#531
   server-side-syntax-highlight`); see [Code blocks](#code-blocks) below.
   **A reference id is a link** where the deployment says what its ids mean (`#730
   reference-links`): `[render] reference_links` lists rules, each a regular expression and an
   address template, such as `{ pattern = '\bD([0-9]{6,})\b', url =
   'https://review.example.invalid/D$1' }`, so `D1234567` in a message links to that review. What a
   group captures is percent-encoded into the address, whose host must be written in the template.
   The words only: never in code, in a link's own text (nor what is left of a link the page
   refused), or in an address (a URL that is not a link, a host or file name, a path with a dot in
   it, an e-mail address; a slash alone is not one, so `D1234567/D1234568` is two ids). The rules
   are checked when the configuration loads, and the search index is built again when they change.
   `src/render/references.rs`.
8. Raw HTML written in a message is shown as the characters it is, and
   [ammonia](https://github.com/rust-ammonia/ammonia) then keeps only a short allowlist of
   elements and attributes; see [Security](#security).

**Single newlines** (`markdown-tables-render`). Chat's old rule drew every newline as a line
break. The owner changed that on 2026-10-26: agents' Markdown is often hard-wrapped, by its writer
at a fixed width or by the terminal pane a reply was captured from, and drawn line for line it read
as prose broken in the middle of sentences. Standard Markdown joins such lines. So a single newline
is now a space for every message; `[render] single_newline = "hard"` puts the old rule back
([Configuration](#configuration)), and a per-sender or per-message choice can be added later in
one place (`newline_rule` in `src/render.rs`). Three kinds of line stay lines under the soft rule:

- a line typed as a bullet, `• item` or `    ◦ item` (how Slack's own text writes a list), is drawn
  as a list item, nested by its indent;
- a line naming a file a Slack message carries (`📎 …`) under another one keeps its own line;
- an agent's title line, `[name] Title`, still ends where it was written.

A message written as a sequence of short lines with no Markdown, such as an address, now reads as
one paragraph. Copy text, speech and search read `content` as before. A thread card's raw root
(`#528`) stops only between units: a paragraph joined from wrapped lines is one unit, so a long one
is clamped rather than cut between its lines.

**A table whose line breaks were lost is repaired.** Slack stores an agent's Markdown table that
was nested under a bullet with its header row glued to the line before it and the next paragraph
glued to its last row: `…scorecard):| Backend | Runs |` and `| alpha | 3 |Most gaps are…`. GFM
draws that as rows of pipes, and a table whose last row carries glued prose would silently drop
the prose as an extra cell. When the line under such a header is a delimiter row with a leading
pipe (`|---|:-:|`) whose cell count the glued row matches exactly, the header is moved onto a line
of its own. Text glued straight after a row's last cell, with no pipe in it, becomes a paragraph
after the table. Code is never touched, and if any repaired header still does not start a table,
nothing is repaired.

**A plain message carries no HTML.** When drawing the text as paragraphs would look the same —
most chat — `content_html` is left off and the page draws `content` itself, so a window of messages
is not sent twice.

**What one body may cost is bounded before it is rendered**, because anyone in the channel writes
the text and it is rendered on every page load. A body past a bound is drawn as plain paragraphs —
the same as a sentence with no Markdown — never as an error and never as unsanitized text:

| Bound | Value | What it stops |
|---|---|---|
| Length | 16 KiB | Everything below is linear in the text, so this holds one body to a few milliseconds. Four times the longest Discord or Google Chat message; a Slack post near its own 40,000-character ceiling is drawn as text. |
| Table cells | 2,000 | GFM pads every row to its header's width, so a wide header over many one-character rows is C × R cells: 2,000 characters made 840 KB of HTML. Counted from the text before parsing; past the budget the message renders with tables off. |
| Depth | 32 | The sanitizer's HTML parser slows with every element still open, so thousands of nested `>` took seconds. |
| Growth | 8 × the text + 8 KiB | HTML far larger than its words, such as hundreds of empty checkboxes, is not sent or kept in the offline copy. |

A body is rendered once and kept: the server holds what it rendered recently, by the body's text,
markup and mention names, so a refresh, a page load and a live event that carry the same messages do
not render them again. Two generations of 8 MiB each, counting an allowance for every entry beside
its text and HTML; a body still being read moves to the newer one, and the oldest are dropped. A window of a hundred messages took 2.0 ms to render before this
cache and takes 13 µs from it.

#### Code blocks

`#531 server-side-syntax-highlight`. A fenced block whose info string names a language the server
knows is drawn with its tokens coloured: keywords, strings, comments, numbers and constants, types,
function names, escapes, keys and tags, macros and attributes, a diff's added and removed lines, and
Markdown's headings, emphasis and links. A block with no language, or one not in this list, is plain
monospace: **the language is never guessed from the code.**

| Language | Fence words |
|---|---|
| Rust | `rust`, `rs` |
| Python | `python`, `py`, `python3`, `py3` |
| TypeScript | `typescript`, `ts`; with JSX, `tsx` and `jsx` |
| JavaScript | `javascript`, `js`, `mjs`, `cjs` |
| Shell | `bash`, `sh`, `shell`, `zsh` |
| JSON, YAML, TOML | `json`, `jsonc`, `json5`; `yaml`, `yml`; `toml` |
| Diff | `diff`, `patch` |
| C, C++ | `c`, `h`; `cpp`, `c++`, `cc`, `cxx`, `hpp` |
| Go | `go`, `golang` |
| SQL | `sql` |
| Markdown | `markdown`, `md` |
| Haskell, OCaml | `haskell`, `hs`; `ocaml`, `ml`, `mli` |
| Lean 4, Agda, Rocq (Coq) | `lean`, `lean4`; `agda`; `rocq`, `coq`, `v` |

Case does not matter, and anything after a comma is ignored (`rust,ignore` is Rust). The list is
`LANGUAGES` in `src/render/highlight.rs`.

**The server sends no colour.** Each token is a `<span>` with one of seventeen short classes
(`hl-k` for a keyword, `hl-s` a string, `hl-c` a comment, and so on), and the stylesheet colours
them once for the dark scheme and once for the light, every colour at least 4.5:1 on the block's
background. The sanitizer allows exactly those classes on a `span`, so a highlighted block is still
nothing but markup this server wrote. A long line scrolls sideways inside its block rather than
wrapping or widening the row.

The tokens are found by [syntect](https://github.com/trishume/syntect) with Sublime Text grammars,
compiled into the binary at build time by `build.rs`: a subset of the collection bat ships (through
[two-face](https://github.com/CosmicHorrorDev/two-face)), and, for Agda and Rocq, which it lacks,
grammars converted from their communities' own; sources and licences are in `syntaxes/README.md`.
The code-block highlighting that comrak itself offers was not used: it writes a class for every
scope a grammar names, hundreds of them, where the sanitizer needs a short fixed list.

**What it costs**, measured on 2026-10-26 in a release build (`cargo test --release --lib
render_timing -- --ignored --nocapture` prints these):

| | Before | Highlighted |
|---|---|---|
| A 200-line Rust block | 0.21 ms | 6.6 ms; the first block after the server starts, 16 ms, which includes reading the grammars |
| 16 KiB of dense code | — | 17 ms |
| The worst input found, at the bounds below | — | about 130 ms: the 80 ms budget and one more line |
| A window of 100 messages, ten with a 20-line block | 2.0 ms | 8.8 ms the first time; 13 µs from the cache after |
| The binary, stripped | 30.3 MB | 32.0 MB (+1.6 MB: the grammars, the regular-expression engine and syntect) |

**What it may cost is bounded**, because anyone in the channel writes the code. A grammar is regular
expressions run over each line, and some backtrack in proportion to the square of a line's length:
sixteen thousand backticks on one line held Markdown's grammar for fifty seconds before these bounds.
A block is drawn plain, as an unknown language is, when it has a line longer than 512 bytes, when
the sum over the body's highlighted lines of each line's length squared would pass 2,097,152 (16 KiB
of code in lines of a hundred characters is 1.6 million), or when highlighting the body has taken
80 ms already, checked between lines. The first two are decided from the text alone, so a body is
usually drawn the same way. The clock is what holds the worst cases found: a long line of
backticks that costs Markdown's grammar 50 ms on its own, repeated, and nesting built up over
thousands of short lines. A body it cuts short, on a busy machine as well, is drawn with its
remaining blocks plain and cached so. The full-text index renders past the cache, so rebuilding
it does not push out what the timeline is reading.

The grammars run on Oniguruma rather than the pure-Rust engine syntect also supports: measured
here, that was 2.5 times as fast and 350 KB smaller. Highlighting makes HTML larger, a span per
token, so a body it would take past the growth bound above is written again without it: its code is
still a code block, in one colour.

A message saved on the device before the field existed is drawn the same way: as its text, never as
markup. Nothing a model reads carries the field: `/messages`, `/digest`, one message by id, the MCP
tools, and `/page` unless the page asks with `render=html`.

**What reads which form.** What a row draws is what the fold measures, what search matches and
what names a thread by its first message. **Copy text copies what was written**, Markdown and all,
because a pasted message should keep its own markup (`#198 copy-message-text`); pinning sends that
text too, and the device voice and the live relay still say the server's spoken form, falling back
to it — which is why `content` still travels beside `content_html`.

The page, its script and its JSON travel **compressed** — brotli or gzip, as the browser offers —
and the live stream and read-aloud audio do not: an event has to reach the page when it happens,
not when a compressor's buffer fills, and audio is compressed already.

### Rich headers

`#242 rich-headers`. The server looks at the first line of every message it renders for the page
(`src/heading.rs`) for a heading an agent wrote, and sends what it finds as `heading`: `tag`, `time`
and `title`, each optional and each plain text, and `cut`, how much of `content` they restate, in
UTF-16 units. A message it is not sure of has no `heading`, and is drawn as it always was.

- **A tag is required**: a leading `[tag]` of one to four words, or a one-word `(tag)` — leading, or,
  from a bot account only, trailing a title as in `Release notes (ops2):` — that the same author has
  opened at least two messages in the channel with. A paren tag needs that second message because a
  parenthesis opens plenty of ordinary sentences; the server remembers recent paren tags per channel
  and author, in memory and bounded, from every read, the live stream and the pins it serves. A
  link, a checkbox, a footnote, `[1/3]`, `(edited)`, `(cont.)` or an aside such as `(thanks)` is
  never a tag.
- **The title** is the rest of the first sentence, up to `:`, `.`, `?` or `!`, with emphasis around
  the whole of it unwrapped. It is left out when it is over 80 characters, holds any other markup
  (an emoji shortcode such as `:tada:` included), or ends mid-line in a full stop with no time, as a
  reply's `Yes. The run…` does.
- **The time** is one clock, `10:52 PM ET`, `15:05Z`, kept as written, and only from just after the
  tag, the end of the sentence, or parentheses inside it. A time anywhere else means no time and no
  title; another parenthesised aside stays in the title, times and all.

**The body is not cut.** The restated words stay in it, marked: in a rendered body the server wraps
them in `<span class="rh-src">` (or gives the class to a first paragraph they fill), only when the
body provably begins with their own rendering, and the sanitizer keeps that one class; a plain body
stays empty and the page marks `content[..cut]` itself. The page hides the marked words while it
shows the heading, so turning **Rich headers** off draws every row exactly as before, and nothing
that reads the text — Copy text, speech, search, the Links filter — sees a difference.

**Where the heading goes is decided by the stylesheet.** Each headed row carries a length class from
its strings alone, and each list is a CSS size container: a class joins the header line only where
the list is wide enough for it beside the row's buttons, and is otherwise the row's first line. No
layout is read, and nothing is cut short with an ellipsis. Like `content_html`, `heading` is sent
only on the routes the page reads.

### Finding something in what is on screen

A magnifying glass floating over the top-right corner of the list opens a field, and the field
filters **the messages already loaded** — the channel and the voice transcript alike, because they
are one switch apart and a filter that came off when you looked at the other list would be worse
than none.

The glass **costs no row** (`#197 floating-search`). It sits on the same line as the freshness pill
("Live · updated 07:23"), so the header stays off the main screen whenever it has nothing else to
carry. It was drawn the pill's height until the owner called it very small (`#211 link-filter`): it
is a 36px disc now, hit at 48px, and the bar it opens is 48px tall with a 17px field. Tapped, it
grows along that line into a bar across the top of the list — field, count, the Links and Pinned
filters, and the glass again to close it — which is also the one place an on-screen keyboard never
covers. With both filters on a 360px phone the count takes two short lines, "2 of 13" over
"loaded", so the field keeps 140px. The glass and the filters keep those sizes under a larger
system font, the way a phone's own buttons do: the text on the bar grows, and the buttons do not
take the field's room for it, so at 150% type the field still shows what is typed. The pill steps
aside while the bar is open, and the list makes room for the bar at its head so the first match is
never underneath it. A reader who moved the control bar to the top keeps it there while searching:
the field no longer shares that row.

**It matches what a row says**, as the reader sees it, and the author's name: a word split by
emphasis marks is one word, a mention is found by the `@id` it is drawn as, and the Markdown source
is not searched. The address of every link a row draws is searched too, so a pasted address still
finds its row (`#217 markdown-blocks`).

**One search language, the same on the page and on the server** (`#521 server-side-search`, settled by
the owner on 2026-10-27): Gmail's syntax — words that must all match, `OR` in capitals between two of
them, `-word` to leave out, `"a phrase"`, parentheses — plus `from:name`, `in:thread`, `in:main`,
`has:link`, and `before:` / `after:` a date (`2026-10-24`, `2026/10/24` or `10/24/2026`, in your time
zone; `after:` includes its day). A term matches anywhere inside a word and ignores case and accents:
`coord` finds "coordinator", `cafe` finds "café". An unknown field (`in:#general`, `has:file`) is an
ordinary word, and an unterminated quote groups to the end of what has been typed, which is the state
the field is in for every keystroke between the two quotes. The rules are written once, in
`src/search_query.rs`, and the page's copy answers to the same conformance corpus.

**Messages match, and the view decides what a hit shows** (`#606 server-side-search`, the owner's
answer to question 2). In **Main** a thread stands for all its children: a root stays when it, or any
reply this page holds, matches. In **All** every message is a candidate on its own, so a combined row
shows when any of its messages matches. Over the **thread cards** a thread with any hit is chosen
("in replies" when only a reply matched), and unpacked it shows only its hits, the rest folded into
lines between them ("… 2 unmatched messages …") that open where they stand.

The count beside the field says **"2 of 13 loaded"**, and the last word is load-bearing. Since the
section above, what is on screen is a bounded suffix of a longer record, so "no matches" and
"nobody ever said that" are different answers and a bare number would let you conclude the second.
For the same reason, a search that matches nothing says so **where the messages were** rather than
only in the corner: every row is still in the list, hidden by a class of its own, so neither pane's
empty state fires and the reader would otherwise get a blank screen. That sentence stands at the
head of the list, and typing — or turning Links or a kind of link off, below — that empties the
list takes the reader there, clear of the bar: the channel's composer still runs below an empty
list, and a reader left at its foot had the sentence above the screen. Text that matches again, or
a kind turned back on, puts back the message the reader was on before the list emptied (see the
next section), and no jump to the newest message is offered over a list with nothing in it (`#212
link-filter`).

A class of its own, and not the `hidden` attribute, because `hidden` is where this page already
records the *other* reasons a row is off screen — To do mode, dismissed, which view is up. A filter
that borrowed it would put archived rows back on screen when the search was cleared.

Rules the page drew itself — the seam between two calls, the date rules — **go away with the rows
they were explaining**. A seam says the agent below it never heard the words above it, and left
standing over a filtered list it says that about two rows that are no longer adjacent.

### Searching further back

`#262 search-load-older`. The owner: *"searching for a term XYZ in two column view found zero hits; in
one column, scrolling up while searching loaded older pages and found 3 ... 2 column view should not
PRECLUDE loading hits."* The search reads only what is loaded, and an older page was read only by
scrolling to the top of the list, which nothing bounded under a search. Measured in Chromium: once a
search had emptied the list, each older page was drawn and then hidden by the search, which moved the
scroll position at the head of the list enough to ask for the next one, and the page read the
channel's whole history back by itself — on Main, which holds no thread replies, a walk to the start
that finds nothing. That is the scrolling that found the owner's 3 in one column. In two columns the
left column is Main, so it found nothing however far back it went. The button at the head of the list
said "Older messages" and nothing about finding.

So **while a search, Links or whose messages is on, scrolling to the top of a list loads nothing by
itself**: the button at its head, or Enter in the search field, is the way further back, and it is
bounded. Close the search, or clear what it filters by, and scrolling to the top loads older messages
as it always did.

While one of those filters is on, each column's button at the head of its list says **"Search before
Oct 3"** — the day that column reaches back to ("Search replies before …" in a thread) — and
**Enter** in the search field, a phone keyboard's Search key, does the same as a press. One press reads
up to **five** older pages, starts no page that the last one's time says would end past **fifteen
seconds**, and stops at the end of the page that brings **three** new matches. Meanwhile the button
says **"Fetching… 50 older messages · Stop"**, and pressing it aborts the read on the wire. Every press is one
more search and nothing chains pages by itself; the button always says how far back the next one
starts. Any change to the search, closing the right column's thread, leaving two columns, another
channel or view, a reply's jump or a filter's own walk back ends a walk where it is, and only one runs
at a time. Main drawn from All's rows reads its own newest page first, for the cursor the walk goes on
from; that read is not counted as one of the five.

What a walk found is counted among messages **older than where it started**, so a message arriving
live or a poll can neither stop it nor be reported as found, and in messages, as the count is: a
combined row is every message it holds, so the count beside the field and the lines between matches
add up. It is said once, under the button, until the search changes: *Found 3 more matches among 98
older messages fetched from Slack, back to Sep 30, 2:15 PM.* A walk always says what it did — *None of
the 50 older messages fetched from Slack, back to Oct 2, 4:10 PM, match.*, *Stopped before any older
messages arrived.*, *Slack sent nothing older this time, though it says older messages exist.*, or
*Could not fetch older messages from Slack: <the reason>.* — where it used to say nothing. The button holds still while the walk runs and the matches open directly
under it, the line above the first saying how many unmatched messages it skips; scroll away while it
reads and the message you scrolled to is kept where it is instead. With nothing matched,
the sentence where the messages were says how many were searched, where, and how far back with no
gaps (`#578 search-status-clarity`, below).

`#578 search-status-clarity`. The owner, 2026-10-27: *"it shows me no hits and a button 'Search before
October 25'. I press it and it does nothing for a while and then shows THE SAME button"*, and of
*"Nothing in the 82 messages loaded so far"*: *"Is that a dense chronological history from time
T0-present? Or just whatever random sparse set we have loaded?"* On Slack one step back of All takes
ten to fifteen seconds (Main's page and up to ten threads' replies through the shim), so a press read
one page; fifty more messages of a busy channel were of the same day, the button named the day alone,
and over a list the search had emptied the walk said nothing. Now the button names the oldest message
to the minute (*Search before Oct 25, 9:02 AM*), so every press that brings anything moves it, and
every walk leaves a note. The sentence over an emptied list says *Searched 82 messages in this
browser, a complete history back to Oct 26, 3:14 PM (no gaps), plus 4 scattered older ones. None
match.* The stretch with no gaps is one the reads proved: the view's pages, each read from the cursor
the one before handed over, and a newest read that reaches down to the newest message an earlier read
carried. One that does not — the page was away while more than a page arrived — leaves the rows below
it *scattered*. Rows saved on the device that no read has checked claim no stretch (*saved on this
device, not yet checked for gaps*). In All on a channel with threads the claim is the top-level
messages and their threads: *every top-level message back to …, and every reply in 20 of their 31
threads*; All is whole only when it reaches the first message and holds every reply, and the notice
under the button counts the threads on screen whose replies All has not loaded. The search runs in
this browser; the server's search of its message cache and the chat services' own search are designed
in `#521 server-side-search` and not built, so nothing says either ran.

**Hide read steps aside while a search chooses rows**, on a chat service with threads, as Fold read
does: an old match is read by definition, and a walk under Hide read would read pages and draw almost
nothing of them. Read matches show greyed, the read mode kept on the device is untouched, and closing
the search brings Hide read back. On a chat service without threads Hide read is a list of its own,
read for itself; there it stays in force, no walk is offered, and the sentence says how to search older
messages instead.

**Main holds a thread's first message and none of its replies**, and that is most of why a search on
the left of two columns found nothing. Main's sentence says so; in one column a search nothing on Main
matches offers **"Search All — thread replies too"**, which opens All with the search kept, and goes
the moment two columns come back (their left column is Main by the layout); in two
columns the cards on the right are found by what the thread's first message says (where the card shows
its summary) and by the replies the page has loaded, and the thread selected there walks its own older
replies. A walk reads only the routes a scroll up reads: no server route is new.

**The cards walk back for their threads' replies.** That was still not enough: a word said only in
older replies was found nowhere in two columns, nor over the thread list, however far back Main was
walked, where one column on All walks back and finds every one (the page suite holds both, and
`tests/two_column_browser.py` lays it out in Chromium). So while a search is typed over the cards — in
two columns, or the thread list on its own at any width, a phone's included — the head of the cards
says **"Search replies before Oct 3"**: the day All's pages reach back to, every reply since then being
held. A press, or **Enter** in the search field where the cards have the keys (over the thread list; in
two columns with the keys in the cards, or once Main has nothing older), reads All's older pages,
which hold every thread's replies, into the page's store without drawing them in any list, by the same
bounds as a column's walk — five pages, fifteen seconds, ending at the page that brings three threads —
and the cards are searched again: a card found by its replies says *in replies*, and its thread opened
on the right shows the reply. Where All has no cursor of its own (never shown, or saved on this
device), its newest page is read first and not counted. Meanwhile the control says **"Searching
replies… 2 of 5 · Stop"**. What it found is said under it until the search changes — *Found 3 threads
in 3 pages (150 messages), back to Sep 30.* — and how it ended is always said, nothing found included:
*Nothing more in 5 pages (250 messages), back to Sep 28.*, *Stopped before any older page was read.*,
*Reached the start of this channel; no more threads match.* Only threads a page it read brought are
counted as found: a new thread arriving live meanwhile is shown but neither counted nor ends the walk. A
reply it read that says every word, in a thread with no card (not among the threads loaded, its first
message older than All reaches), is said after it, so "back to" claims no more than was searched: *1
more thread with a matching reply is not among the threads loaded: Older threads… loads more.* Once All
reaches the start of the channel
no walk is offered, and a list the search empties says *No threads match that search — all of this
channel is loaded.* A change to the search, a thread selected on the right, the cards leaving the
screen or another channel ends it where it is, and it and a column's walk end each other.

### Searching the server's copy

`#605`-`#608 server-side-search` (`#521 server-side-search`). The owner, 2026-10-27: search our own
server first; upstream search is deferred, so say "no upstream search"; and say exactly what was
searched. While a search is typed over a channel and the server keeps a message cache, the page asks
the server a moment after the typing pauses, for the matches it holds **older than what this page has
loaded**, and draws them **alone**, newest first, each with **Show in channel**, the in-app jump
(`#543 in-app-message-links`). **More from the server** goes on where an answer stopped (a search
tests about 20,000 messages of a channel per answer). A line above them says what was searched:

> No upstream search · this page: back to Oct 26, 3:14 PM · server: back to Sep 2, 9:00 AM (still
> expanding) · 4,182 messages searched

"(complete)" means the server holds the channel's whole history: its walk reached the channel's
beginning recently (`#595 cache-full-history`). "(still expanding)" means that walk is under way. Where
the server did not search, the line says why: it keeps no copy, answering from its copy is off
(`[message_cache] serve`), its account is still being checked, the chat service refused its
credential, access to the channel is in doubt, or this device holds the read-only token. The server
answers only from what it may hand out, under the rules a served read keeps (`src/server_search.rs`).

**All channels**, a checkbox under the line, searches every channel the server answers for (the current
channel is the default); each hit names its channel. **Search further back** asks the server to gather
this channel's older history next (`#602 history-settings-and-limits`' prioritize), at the chat
service's pace; the line says how far back it has got, the server's copy is searched again each time it
grows, and the button becomes **Stop gathering older history** until the walk is done or you stop it.

The routes are `GET /api/v1/channels/{id}/search?q=&tz=&below=&limit=&include_system=` and
`GET /api/v1/search?q=...` (read scope, both tokens since `#1338`; a read caller's search changes
no server state). Each answers with the hits, rendered as a timeline's messages are, and per
channel how far back the search reached (`searched_back_to_ms`), what the server holds
(`held_from_ms`, of top-level messages only where the channel has threads), `whole`, `expanding`,
and where to resume. The server's own system messages stay out unless `include_system=true` asks
for them (`#3468`; `false` or absent hides them, and `=1` isn't a spelling). Hidden, they leave in
the SQL before the budget and the limit, so a definition exchange can't spend the rows or slots an
ordinary hit needed; shown, they stand in `hits` where they stand, marked. Transcript hits ride
apart either way under a limit of their own, and that cap doesn't move where the search resumes,
so older transcript matches inside a vouched stretch aren't carried.

### Nothing moves the list but the reader

`#280 scroll-stability`. The owner: *"I swear I just saw an instance where it jumped me to the bottom of
the screen in the main message view (two column mode)... I don't think I touched anything. I think it
was something updating underneath."* It was a read: every refresh took the reader's place as it went
out and settled to it when it landed, seconds later behind a bridge, so a reader on the newest line who
scrolled up while it was out was thrown back to the bottom. The rules, in both columns:

- **A read settles to where the reader is when it lands**, never where they were when it was sent: a
  reader up the list keeps the row they are on, within a pixel, and only a reader still on the newest
  line follows it. That holds for the first read behind the rows this device saved, too.
- **A message arriving live is followed only by a reader already on the newest line**, asked before it
  goes in; everyone else is left exactly where they are and offered the jump to it.
- **The reader's own act never follows the foot** (`#2076 vibe-talk-top-anchor-policy`, owner request
  304): in the channel lists, for any user-caused height change — clicking to select or expand a
  message, folding or unfolding, the action row, a quote or reply box — the top of the touched
  message stays where it is and everything below it moves, including at the end of the history,
  even if the list's foot lifts off the composer. (The call transcript is not a channel list: a
  tapped card there keeps the foot it was following, `#431`.) One rule, in the one scroll owner
  (`createScrollKeeping`): such a change is held on its touched row's top and never consults the
  pinned-to-the-foot restore, the collapse act has no foot branch, and while the act settles the
  foot keepers write nothing. Only the acts that change a message's height open that hold — a
  fold, an expand-all step, a details sheet — never a navigation key or a selection press. A shrink at the
  very foot whose top must hold stands in room the owner holds past the foot (as the right column's
  rooms do, `#338`/`#459`), reclaimed by the reader's next scroll or deliberate write to the foot.
  An arrival that lands while an act is settling is counted on the Newest chip and never undoes the
  touched row's anchor, with no retroactive follow when the act clears: only a later arrival whose
  own capture finds the reader at the foot sticks. Before this, at the end of the history the
  touched row's bottom was pinned and its top absorbed the whole change (-226px on a phone,
  -104px at desk width). `tests/top_anchor_browser.py` (DAG step `top-anchor-browser`) measures
  the touched top on every frame for each act, at the end and mid-list.
- **A shrink holds what the reader is looking at** (`#2091 vibe-talk-shrink-anchor-policy`, owner
  requests 307 and 308): archiving (Done) in Fold read, and any collapse of a message to a fold
  line, is a shrink held by the same scroll owner under one numeric invariant — for every
  reader-caused height change the chosen anchor's viewport Y moves at most 0.5px, stated once in
  `anchorpolicy` (`anchorInvariantHolds`) for the page, the tests and the live debug mode. Where
  the item's top is on screen the content above holds and the content below moves up; where its
  top is off-screen above and its bottom is on screen the content just below holds; where it
  spans both edges the seam at the fold line lands at the viewport's centre. Arrivals while the
  reader is idle at the bottom are the one exception. The shrink opens the `#2076` hold, and the
  next-unread move after a Done waits for the shrink to settle, then lands as its own explicit
  move. `tests/shrink_anchor_browser.py` (DAG step `shrink-anchor-browser`) measures the anchor
  on every frame for the three cases, and fuzzes random acts against the same invariant.
- **A message the stream has drawn stays drawn** (`#310 stale-live-read-flicker`). A read asked before it
  arrived, landing after, never takes away a message that arrived meanwhile. Two live messages a moment
  apart used to have the first one's read redraw the list without the second for a dozen frames. Reads
  are ordered by when they were sent, not when they land: each copy of a message the page holds is as
  new as the read that brought it, or as the moment the stream delivered it, and a read changes only
  copies older than itself. So a read sent earlier that lands while a later one is out does not stop
  the later one from bringing an edit or a removal. The stream carries no edits, though: its copy is
  newer only in being there. A read that carries the message still brings its text, so a bot's
  placeholder, drawn and then edited to its answer while a read was out, shows the answer when that
  read lands. A reply count or a thread record the stream puts on a message makes it no newer than it
  was.
- **In the right column, a reader on the newest line stays on it** when what is in the list changes size
  under them with nothing scrolled — above all the card under the pointer drawn whole — and a reader up
  the list is held by the card or row they are on. Main keeps `#207 scrollback-jump`'s rule: a newest
  message growing under its reader with nothing redrawn offers the jump to its end.
- **A thread opens at its foot** when nothing in it is unread, or only its newest message is (unless
  that message is taller than the screen, when its head shows); one with older unread messages still
  opens on the first of them (`#221 read-modes`). The list of threads opens at its foot and stays there.
- **Moving the focus never scrolls a list** unless what takes it is off screen, and then the least that
  shows it. ] and [, j and k, and Tab scroll nothing in the other column.
- **Mouse movement or hover never scrolls anything (`#1144 scrollback-typing-jump`).** The mouse resting
  on a selected message or card used to glide the other column to its counterpart after 1.5 s (`#261
  two-column-connectors`), on the highlighted card while one showed (`#277 thread-card-focus`). The
  selection outlives the pointer, so simply crossing between columns moved one of them with nothing
  touched. The links are still drawn and still point the way; only an explicit keyboard selection move
  may scroll its row into view, minimally.
- **A view key shows the view where it is read, and nothing moves it after** (`#281 view-keys`). Ctrl+3
  (Cmd+3 on a Mac) opens the thread list at its foot, as two columns open their cards; Ctrl+1 back to Main
  finds the reader where they left it, since Main stays laid out behind the list; Esc or Ctrl+2 back to
  All, from a list opened from All, finds them where they left All, from the place read as the list came
  up — Main lacks All's replies, and a place near All's foot taken through Main came back at All's foot;
  otherwise Ctrl+2 and Ctrl+4 show All and two columns at their newest or the reader's place, and the
  cards keep theirs between the thread list and two columns. A send card docked under the list makes its
  column of cards shorter than two columns' right column, so a reader near the list's foot is at the foot
  of the cards beside Main; Ctrl+3 back finds them where they were in the list, unless they moved the
  cards in two columns. Before, it found them at the list's foot: at a desk with a long draft up, every
  reader 60 to 300px up the cards. The cards are placed once the view picker says the new view: it is as
  wide as what it says, and "Thread list" wrapped a desk's dock onto a second row after the cards had been
  put at their foot, which left the list 43px above it. In the thread list, as on the right, a reader at
  the foot of the cards stays there as they change size, and as the dock grows under them whenever it
  does: there the dock is only as wide as the reading column, and on a reload in the thread list its last
  button came in about 30 ms after the cards were placed and wrapped it, which left the list 43px above
  its foot for good. The same keeps the cards beside Main at their foot when a channel's longer name wraps
  the dock.

`tests/scroll_stability_browser.py` (DAG step `scroll-stability-browser`) measures them in Chromium at
1280x800 in two columns and 412x915 in one: the first row on screen and its offset through live
messages, a refresh, the read sent from the newest line and landing after a scroll, summaries and focus
moves, and at the desk, sampled at every frame for 2.5 s, the mouse crossing the cards to the dock and to
the top bar, ] on its own, and the mouse going on from a card it highlighted over another card to the
dock; a reader on the newest line following; the threads and their list opening at the foot; and the view
keys, each held 2.5 s: the thread list at its foot from two columns, Main and All, Main coming back where
the reader left it, a thread opened from the list at its foot, a reload in the list at its foot with the
desk's dock on two rows, and nothing moving after any of them. `tests/stale_live_read_browser.py` (DAG
step `stale-live-read-browser`) samples every frame in Chromium while two live messages arrive with the
first one's read answered late, and requires the second message's row in each; its negative control, the
page without the fix, must miss it.

### Room past the right column's foot

`#338 column-overscroll`. The owner: on a desktop monitor the newest card in the right column sits at the
very bottom of the screen, where the reader's attention is but which is the least comfortable place to
read. So at a desk (the stylesheet's desktop block) the right column — its cards, a thread in it, and the
thread list on its own (Ctrl+3) — scrolls on past its foot into blank room, as far as brings its last
card's top to half the column's height. The foot is still where every list opens, lands and is followed
from, its scrollbar at the bottom; the room opens only as the reader goes on down from the foot: a turn of
the wheel once the wheel and the list have rested there for 150 ms (`OVERSCROLL_REST_MS`), PgDn or Space
pressed afresh, or the down arrow pressed afresh on the last card. A fling of the wheel or a held key
stops on the foot, and the next turn or press goes on. In the room the reader is at the newest: the jump
stays down, a reply arriving opens in the room under the card they are reading (only one taller than they
are past the foot takes them to it), the room is fitted again to the last card as it changes, and the
last card changing size under them — pressed and shown whole, put out — is fitted to before the frame is
drawn and left where they had it. The composer's keepers leave them there too: the side box growing
under their typing (`#340 composer-grow-box`), or Grow ticked or unticked, follows the foot rather than
the end of the room. A draft docking under the cards while they are in the room is a follower like an
arrival: one taller than they are past the foot takes them to the foot, as above. The room closes as they go back up past the foot, after 700 ms resting
at the foot without going into it (`OVERSCROLL_IDLE_MS`), on End and the Newest chip, and when the column
shows anything else: another thread, layout, channel, view or screen, or another search or filter. A
slow notched wheel goes into the room turn by turn; a main thread stalled for 150 ms in the middle of a
fling can make it look like a rest, and the next turn goes into the room. A thread opened across the
window from the thread list is in the left column's list and gets no room, nor does Main.

`tests/column_overscroll_browser.py` (DAG step `column-overscroll-browser`) walks it in Chromium at
1280x800 and 1920x1080: the cards, a thread on the right and the thread list on its own, the wheel, the
keys, a press on the last card, a search in the room, a reply arriving in it, and a fling judged only on
turns closer together than the page's rest as the page heard them; then six negative controls, each a copy
of the page with one part taken out, which must fail at the check that part answers for.

### A filter keeps your place

`#243 filter-keeps-selection`. The owner: *"when you adjust the filter, the highlighted message MUST
stay on the screen. Ideally it stays on the screen in the same Y location without a 'jump.'"* His case
was finding a pin: search, **Pinned**, select the message — and as soon as the filter was cleared, the
list jumped and the message he had just found was gone.

So every change of what the list shows keeps the reader's message where it is on the screen: the
search text typed or cleared, the search closed (Escape or the glass), **Pinned** and **Links** on or
off, **PRs**, **Commits** and **Actions**, and **Show read**, **Fold read** and **Hide read**. The
message kept is the **selected** one while it is on screen — chosen by the keys, the mouse, or
silently by a tap — and otherwise the one at the top of the screen, or the newest line for a reader
on it. Afterwards it stands at the same height, as near as the ends of the list allow:

- a pin that is the second part of a post the channel combined into one row stands where
  it stood in the Pinned list, and the part above it goes above the screen's line, not below it;
- under **Fold read**, a message folded into a run is kept by the run's line;
- a message the new filter hides is replaced by the **nearest one shown**, in channel order, and
  when it was the selection the status line says why — "Not pinned", "Filtered out", "Hide read
  hides it". Turned back without a scroll, the filter is a round trip: the message comes back where
  it was;
- a message older than everything loaded — a pin from earlier in the day, chosen under Pinned — is
  **walked back to**, at most ten pages, while the head of the list says *Loading earlier
  messages…*, and then put where it stood. A reader who scrolls, presses in the list or jumps
  somewhere meanwhile ends the walk where it is, and is not pulled back when a page lands;
- the selection goes with it, lit and focused as it was.

Nothing else moves it afterwards until the reader scrolls or does something in the list: not a
message arriving at the newest line, not a refresh landing behind the change, not the chips under the
list changing height, and not a thread's landing on its first unread message. The reader's own act
ends that — a press or a tap in the list, another message chosen by the keys, the mouse or the focus,
a key that acts on a message, a fold opened or closed, **Collapse all** or **Expand all** — and from
then on the page keeps their place as it does everywhere else, from where they are. So a message
folded just above the kept one stays where the reader saw it, and a reader on the newest line who has
moved on is followed down to new messages again. A view switch is not a filter, and keeps its own
landing rules. At the head of the Pinned list nothing steps back through the channel's history
behind it: older history adds no pin to that list.

### Only the links

`#211 link-filter`. The chain-link button in the open search bar, immediately left of Pinned, turns
on the **Links** filter: the list keeps only the messages that hold a link, and each of those shows
**its links and nothing else**, one per line, under its author and time. Every one is a real link
that opens in a new tab; an address longer than the screen is cut short with an ellipsis while the
link itself stays whole, and a long press shows where it goes. A tap on a link opens it and does
nothing else to the row — no fold, no read-aloud in reading mode, no details sheet.

It reads **what the search reads**: the messages loaded in the view on screen — the channel in
Main, All or a thread, with whatever Hide read leaves out already gone, or the voice transcript —
and nothing is fetched, so the count says "1 of 13 loaded" for the reason the search's does.
Every filter in force has to hold: typed text narrows the rows with links to the ones whose message
matches it, and with Pinned on as well it is the pins that hold a link. When nothing is left the
list says which answer it is: no links in what is loaded, none of the pins has a link, or none of
the messages with a link matches the search. Closing the search bar turns it off, as it does
Pinned.

**A message the server rendered lists the links it draws** — its anchors, by the names they are drawn
with — so the Links view and the row never disagree about what is a link (`#217 markdown-blocks`;
see [How message text is drawn](#how-message-text-is-drawn)). A GitHub address drawn with a short
label is listed by that label (`#227 github-link-abbrev`); the kinds below still read its address. The rules below are for text no
server rendered: a voice turn, a message being sent, a message saved before rendering existed.

Only **http and https** addresses become links; `javascript:`, `data:` and anything without a scheme
never do. Three forms are read: a bare address, with the sentence's punctuation after it left off
and a closing parenthesis kept only when it pairs with one inside the address; the angle brackets
chat services send, `<https://…>` and `<https://…|name>`; and a Markdown link,
`[name](https://…)`. A Markdown or angle-bracket link shows its **name**. A Markdown link that is not
complete and well formed — brackets that do not pair, an empty name, a target that is not http(s) —
shows the address written inside it, if there is one, and never a name. An address that appears
twice in a message, or in the messages one combined row stands for, is one line.

**PRs, Commits, Actions, Issues, Files and Other** (`#212 link-filter`, `#266 link-filter-kinds`).
While Links is on, six toggles hang just under its button — centred under it, or right-aligned under
the end of the bar where centred would run off the screen — each a full 44px target, all on until the
reader turns one off. Every link is of exactly one kind, so between them the six cover every link,
and turning one off takes that kind out of the view:

- **PRs** — a pull request, `/OWNER/REPO/pull/N` and anything under it (its files, its checks, a
  comment), and the `/pulls` lists;
- **Commits** — `/commit/SHA` (seven hex digits or more), `/commits/…`, `/compare/…`, and one commit
  seen from its pull request, `/pull/N/commits/SHA`;
- **Actions** — `/actions/…` (runs, jobs, workflows), a check run's `/runs/ID`, and `/checks`;
- **Issues** — `/issues` and anything under it: an issue, a comment on one, a new one, a list;
- **Files** — a file or a folder of the code at a branch, a tag or a commit: `/blob/REF/…`,
  `/tree/REF/…`, `/raw/REF/…` and `/blame/REF/…`, and a file on `raw.githubusercontent.com`;
- **Other** — every link none of those claims: a document, a wiki page, a release, a discussion, a
  repository's own page, and anything on any other host. It is the catch-all, so turning the first
  five off leaves exactly the documents.

The first five are read from addresses on `github.com` or `www.github.com`, in any case, inside a
repository (and, for Files, `raw.githubusercontent.com`); the query, the fragment and a trailing
slash are ignored, and a Markdown link is judged by its address, not its name. A row left with other
links shows those; a row left with none goes, and the count says so. The number beside each name is
how many links of that kind the messages in view hold, on or off, so a reader can see what turning
it back on would bring ("99+" past ninety-nine), and the six numbers add up to every link in view.
On a phone the six with their numbers are wider than the screen, so the row stays inside the bar and
scrolls sideways: a swipe across it brings Other into view, and a button reached by Tab or a tap is
scrolled wholly into view. When nothing is left, the list names the kinds that did it — "No links left
once PRs and Other links are hidden — turn them back on under the Links button." — and over Pinned or
a search it says the same of the pins or the matches. The choice is kept on the device, as the page's
other view preferences are, so a reader who always turns them off does it once; with nothing kept,
every kind is on, and a choice kept before Issues, Files and Other existed still holds with those
three on.

**URL** (`#620 link-url-chip`). First in the same row, apart from the kinds: pressed, every link in
the view is written as its whole address rather than its name or short label, wrapped after its
slashes so a phone shows all of it, and still a link to the same place; pressed again, the names come
back. It changes how the links are written, never which are shown — the kinds still choose those, and
the search text still finds a message by the words and addresses it holds. Off is not struck through,
because it hides nothing. The choice is kept with the owner's other settings on the server, so every
device writes the links the same way; with nothing kept it is off.

### Choosing a view sits beside choosing the channel

`gchat-thread-selector`. The second picker on the control bar, immediately right of the channel
picker and always there on the channel view, chooses how to read that channel — since `#281
view-keys`, one of four views, which Ctrl+1 to Ctrl+4 (Cmd+1 to Cmd+4 on a Mac) choose in the same
order, from anywhere on the page, a message box or the search included; Ctrl+0 (Cmd+0) goes to the
call's view, as the view switch does (`#525 cmd-0-voice-view`):

- **Main** (Ctrl+1) — messages posted to the channel itself, with each thread's first message;
- **All** (Ctrl+2) — every message, threads included, in one history;
- **Thread list** (Ctrl+3) — a card for each thread, across the window (see below);
- **Two columns** (Ctrl+4) — Main on the left and the thread list on the right, offered only on a desk
  window at least 1000px wide;
- then **about one phone screen of threads** (eight), most recently active first, each as
  `age · replies · name` — for example `1d18h · 16 · Release checklist` — to open one directly.

The bare `1`, `2` and `3` that chose views before are retired: kept beside the chords they would
have had to change meaning (`2` was the Threads screen, `3` All), and a key that silently does the
other thing is worse than one that does nothing. In a browser tab, Chromium hands the page Ctrl+1 to
Ctrl+8 before its own tab switching (they are not among the shortcuts it reserves), so the page takes
them; in the installed app there are no tabs to switch. A browser that keeps them for its tabs
switches tabs instead, and the picker chooses the same four views.

A thread has **one name everywhere**: the summariser's display name when the server has one, else
the provider's title, else its first message's first line. The picker shows it shortened; the
heading over an open thread shows the same facts and the same name with more room, and both change
together when a display name arrives later. Ages use one compact scale: `now`, `59m`, `23h`,
`1d18h` (a whole day is just `3d`), `12d` from ten days, `6w` from four weeks, `2y` from a year.

The **thread list** is the right column of two columns on its own, across the window, at every
width, a phone's included: one rendering of the channel's threads, so the two never drift apart. Its
heading says **Thread list**, with its chips beside it; each card is the thread's name and summary
where the summariser has given them, else its first message, three lines at most, then how long since
it moved, its replies and how many are unread, newest activity at the foot. **Older threads…** above
the oldest card reads the next page of the channel's thread list where the reader is, and a failed
read says so over the cards it left as they were, the button staying to try again. The cards work as
the right column's do in two columns (`#279 thread-card-focus`): a click, a tap, or Enter on one
highlights it, shown whole, and greys every other card's edge; its own **N replies · M unread**
button, or → on the highlighted card (else the one the keys are on), opens its thread across the
window, and Back, Esc or ← comes back to the list. Esc on the list itself, with nothing smaller open
(the search, a menu, a box with text in it, a picker, a highlighted card, whose highlight the first
Esc takes off), goes back to what the list was chosen from: one column on the view it showed — Main,
All, or a thread, in the channel it was chosen in — or two columns, where the window still draws them,
their button going back to what it did then. A thread opened from the list is never what Esc goes
back to, since its own Esc is the list. What the list and two columns were chosen from is kept for
the window (`vibe-talk.voice.columns-before` in its `sessionStorage`, beside the layout), so a reload
keeps both ways back. The search filters the cards, and its count says how many threads it left; Pinned, Links and
whose messages, which have nothing to filter among cards, are not shown over it. It replaced the
Threads screen that **… Older threads** in the picker used to open, which listed the same threads a
second way and took no view key to leave. It only reads, so a read-scope token can use it.

The floating chips over the list (Summaries, Undo, Expand all, …) keep their height clear under
the channel composer, so scrolled to the end they never cover the box you are typing in.

Opening a thread lands on its **first unread message**, expanded, just under the floating pill, with
the thread's first message above it when both fit in the upper half of the screen (`#221
read-modes`). A thread with nothing unread opens on its newest message, folded, as before. That
happens once, on entering: a message you fold again stays folded through every refresh after.
A thread that began before All's window is drawn at once from the replies the page already holds
(`#220 view-switch-instant`) and lands on the first unread among them, expanded. Those replies never
include the thread's first message, so the read behind them brings it in, with the older replies,
and the landing is made again as though they had all been there from the start: the first message
goes to the head when both fit in the upper half of the screen, as above (under Fold read: the
first message, then "… 12 read messages …", then the expanded message), and otherwise the unread
message stays exactly where it landed. Either way it stays expanded, even when the read joins an
earlier message of the same author onto its row, and another read that overtakes this one (a live
message, the poll) keeps the landing too, as you left it: once you have opened the read messages
under the first message, no read takes you down past them to the unread one. When none of those
replies is unread, the landing waits for that read, and does not move you if you have scrolled
meanwhile, or if that read fails.

The threads it lists come from what the page already holds, so opening it costs no request.
Touching it also reads the channel's thread list in the background, at most once a minute, so the
next look names every thread. On a channel whose provider has no thread timelines
(`thread_api = "off"`), the picker stays, offers only Main, and is inert. The Main / Threads / All
tabs that used to sit over the list are gone.

### Choosing the channel is a control, not a line of the scrollback

The picker used to be a row at the **top of the scrolling region**, above the log. That is the
whole of the defect that was reported against it: the control for choosing *what you are reading*
scrolled away the moment you read anything, and getting back to it meant scrolling a channel to
its beginning.

**Paging made it worse, and that half was ours.** Once reaching the top loaded another page,
scrolling toward the picker prepended history above it — so it receded as you approached, and on a
channel of any size it could not be reached by scrolling at all. `#83 channel-selector-in-bar`.

So it moved onto the **control bar**, which `#58 control-bar` built as a packing container for
exactly this, and the fix is placement rather than tuning: with the picker out of the scrolling
element, the automatic step back is free to keep working as designed and nothing here touches
`OLDER_TRIGGER_PX`.

It is the **first** member of the pack, and that is the reachability argument rather than a taste
one — the pack scrolls sideways when it is full, so the member at its left edge is the one on
screen without scrolling anything. It may shrink but never grow (`flex: 0 1 auto` against the
`flex: 1` every `select` inherits from `style.css`), because a member that grew would take the
width the pack holds for the buttons beside it.

**Every member of the pack says which views it belongs on**, in one table (`PACK_VIEWS` in
web/voice.js) rather than in a branch. The rule is where the member's effect lands: the picker
names what the channel view is reading; Prompts goes out through `sendUserMessage`, which draws
the line into the **transcript** and needs a live call, so on the channel view it is a control
whose whole result appears on a screen you are not looking at (writing to the agent is not on the
bar at all since `#241 voice-composer`: its box is in the transcript); and Read new decides what
happens to an arriving message *during a call*, so it belongs where the call is. A member with no
line in the table is hidden everywhere and the page suite names it; there is no default, because a
default is how a control ends up on a view nobody chose for it.

That is a layout decision as much as a semantic one, and it is **measured**: the bar is one strip
on a 375px phone, six controls do not fit on it, and the pack scrolls — so a control pushed past
the pack's right edge is exactly as unreachable as the picker used to be. "The bar fits on a
375px phone" costs whatever `renderControlBar` really leaves visible against widths read
out of web/voice.css, on each view and in text mode, and the same test proves it is not vacuous by
showing that the strip as it stood before the prompts tray — every canned prompt a member in its
own right — overflows by about 55px. That arithmetic is also **why the tray came first**: Read new
is on the strip at all because collapsing the prompts gave a slot back, and it is a cycling button
rather than a `<select>` because a `.bar-select` needs 5rem the call view does not have.

**Refresh stays where it is.** It is a re-read of what is already on screen rather than a choice
about what to read, it keeps your place, and a keyboard reaches it wherever the list is scrolled
to.

The screenshot state `30-channel-picker-in-bar` is the check written for the acceptance criterion,
because "unreachable" is ultimately a measurement a layout engine makes: it walks the channel back
several pages, parks mid-history, and asserts the picker is inside a 375px viewport on all four
sides and did not move by so much as a pixel across the whole walk. **It has not been captured.**
No host this has run on has had Playwright or Chromium, so what is checked today is the offline
arithmetic above and `--self-test`, which confirms the scene is *pinned* to those claims without
rendering a frame. The same is true of `31-pull-to-refresh-armed`. Both are written and neither is
evidence yet; the first run with a browser is what turns them into any.

### What to call a channel

`#39 channel-alias`. A channel arrives with two names and neither is sayable: the snowflake
`1532416065114607829`, and whatever `label` was written in the configuration file — which is often
something like `build noise`, chosen when there was one channel and nobody was addressing
it out loud. The motivation is the next feature rather than this one: with several channels
configured, *"ask the build channel"* has to resolve to something, and a short name you chose
yourself is the only candidate.

So you can **give a channel a name of your own, in this app**, from Settings. The alias wins
wherever the configured label showed; the label is the fallback, and clearing the alias returns to
it. `ChannelInfo::display_name` is the one place that rule lives, so the picker, the head of the
channel and the digest header cannot come to disagree.

**Everywhere the page names a channel, not just the editor.** In the browser the rule is a function
called `channelName`, and a test in `src/http/api.rs` over the bytes of `web/voice.js` asserts that
it consults the alias with the label as its fallback, and that every place the page names a
channel goes through it rather than reading the label. When `#39` landed, an older page at `/`
still printed the configured label while the app and the voice agent used the alias — one
deployment showing two names for one channel, the disagreement `display_name` exists to prevent,
and the third time a fix had reached one page and not the other after `#52 operator-timezone` and
`#62 message-count-accuracy`. That page is gone (`#302 root-is-the-app`); the guard keeps the one
page there is from growing a second opinion.

**It is ours, and it is local.** It lives in the `#64 storage-backend` store beside the read
state, exactly as `#50 todo-view`'s "dealt with" marks do — the same posture, and for the same
reason. It is never sent to Discord, renames nothing there, and nobody outside this deployment
sees it. Every answer that sets or clears one carries a standing statement saying so, and the app
shows *that* sentence rather than one of its own.

**The voice agent hears it too.** `list_channels`, the digest header and the tool manifest all
name the channel the way you do, so the name you say out loud is the name the model was
given. That is a read of local state on the way out; nothing about it is a write to Discord.

**The agent cannot choose it, and the reason is not the scope.** A hosted voice agent is routinely
given the write token — `post_reply` needs it — so gating a rename behind the write scope would
not keep a model out, and this README is not going to claim it does. What keeps it out is that
**there is no tool**: the MCP manifest offers none at either scope, and `dispatch` refuses any name
it cannot find there. `tests/alias.rs` asserts both, with the write token, and the page suite
asserts the browser half — nothing arriving on the conversation socket reaches the alias route.

Retention deliberately does not reach this table. There is at most one row per configured channel,
so it cannot grow with use, and an age bound would be worse than absent: it would put the
configured label back months later with nothing on screen saying why. `DELETE /api/v1/storage`
still takes it, because "erase everything" has to mean everything.

Out of scope, and stated so nobody reads more into it: the agent changing an alias, renaming
anything in Discord, and multi-channel addressing itself — which this only prepares for.

### Taking a channel off the list

`#199 removable-config-channels`. Every channel in the list can be removed from Settings, including
the ones the configuration file names. The owner could not remove the deployment's one configured
channel: the server refused to delete a channel its file names, and the page did not offer the
button.

**One verb, two meanings, decided by the server.** `DELETE /api/v1/channels/{id}` on a channel
added in the app forgets it, as before. On a configured channel it **hides** it instead. The server
reads that file and never writes it, so deleting the channel would last until the next restart and
then undo itself. A hide is a row in the store, and it lasts. The file still says which channels
exist; the store records which of them you took off your list. Without a store the hide is refused
with `storage_not_configured`, rather than held in memory until the next restart.

**Removed means gone everywhere, not just unlisted.** A channel taken off the list leaves `GET /api/v1/channels`,
client-config's `channels`, the inbox, the live poller, diagnostics, and everything the voice agent
is told. Every channel-scoped route answers `unknown_channel` for it, exactly as for a channel the
file never named, so nothing reads it, posts there, or streams it. All of that follows from one
place: `AppState::channel` and `AppState::all_channels` subtract the hidden set, and every consumer
already goes through them.

**Hide is the quieter verb beside it** (`#3418 hide-channel`). The owner: "if I remove it, I
assume it will be completely removed from the server and for example agents using the vibe talk
CLI will no longer be able to find messages from that previous work channel that is now
deprecated. Whereas if I simply hide it, it will stop polluting my channel picker in the app but
will still be available to search." So hiding writes no channel state at all. It's a synced
setting about the picker (`vibe-talk.voice.picker-hidden-channels`, `#457 settings-server-side`),
carried to open pages on the settings stream, which leaves the server's list, its cache, search,
the voice agent and the CLI exactly as they were. While any channels are hidden, the bar's picker
ends with **Hidden (n) ›**; choosing that chooses no channel, and the picker redraws as a submenu
— **‹ Channels** and the hidden ones, each level grouped by service on its own — and opens again.
The channel being read is never lost at either level, a search hit or a link into a hidden channel
moves the picker to its level, Alt+arrows skip what's hidden, and Settings' own picker still lists
every channel, because that's where **Show in picker** puts one back. Removing a channel clears
its hide choice, so putting it back later doesn't keep it out of the picker.

Documents shares that picker (`#3417 docs-channel-filter`), so it shares the submenu too. **All**
stands first at either level and still includes hidden channels' documents, while a hidden channel
picked from the submenu scopes the list without moving the channel being read. Looking through
Hidden, leaving it, another device's hide and Alt+arrows all follow the Documents scope there
rather than the channel behind it, and only a channel removed from the server sends that scope
back to All.

**Getting a removed channel back.** Settings lists them under **Removed channels**, a fold at the foot of the
Channels section headed with how many there are (`#401 hidden-channels-fold`), each with
**Put back** (`DELETE /api/v1/channels/{id}/hidden`). Adding it again also works, by its id or
from Browse channels, where a removed channel is offered like any channel not on the list. Either
way the file's label and write policy apply, not the ones typed when adding it. Adding from Browse
still asks the bridge to resolve the link, as every add does, but nothing is ever unregistered
upstream for a configured channel, and removing one touches nothing upstream at all. client-config
sends the hidden list only to a write-scope caller, because only that scope can show one again.

**With every channel removed** the list is simply empty, and the server answers every listing with an
empty one. The page says so and points at Settings, where *Add a channel* and the removed list are.
Every channel hidden from the picker is different: the server's list hasn't changed at all, the
submenu is then the only list the picker carries, and the channel being read stays being read.

**Only the owner edits the list.** Both routes take the write token, and there is no MCP tool for
either, for the `#39 channel-alias` reason: the list is the owner's. `tests/hidden_channels.rs`
asserts that with the write token.

What it does not change: `[[channels]]` must still name at least one channel. A deployment can
reach an empty list at runtime, but a file with no channels is still refused, because that is far
more often a configuration mistake than a deliberate choice. The startup probe still reads every
channel the file names, hidden or not, because it checks the file, not your list. An id hidden and
then removed from the file stays recorded, and hides the channel again if the file names it later.

### Messages read automatically

`#196 auto-read-noise`. A coding agent posts `_Working…_` as a thread reply while it works, and the
real answer arrives later as a separate message. In the owner's main space nine of the latest fifty
messages were exactly that, and each one was an unread row, a to-do item, and a line of every
digest. So the server keeps a short list of **noise rules**, and a message matching one counts as
read without anybody tapping Done. The list starts as one rule, `Working…`, and is edited in
Settings under *Mark-read automatically* (*Read automatically* until `#347 settings-prose` gave it the
owner's name).

**The matcher is deliberately trivial.** A rule matches when the message's WHOLE text equals it,
ignoring case, extra whitespace, `_ * ~` emphasis around it, and `...` versus `…`; a rule ending in
`*` matches how a message starts instead. A message that merely begins with "Working…" and goes on
is a real message and is not matched. Not a regular expression, on purpose: a rule hides messages
from the person it is for, so what it catches has to be predictable by reading it.
`src/noise.rs` holds the matcher and the one sentence Settings quotes about it.

**Evaluated on every read, never recorded.** Each message the server serves is judged against the
rules as its text reads now and carries `noise: true` when it matches — the page,
the count, the digest and the agent's tools all read that one flag. Nothing is dismissed — not
even by **Clear the backlog**, which sweeps only the messages that wanted attention and so never a
placeholder — so a placeholder later edited into the answer is unread again, and removing a rule
brings back everything it caught.

**The chat bridge's own warnings count as read too.** `#3401 bridge-warnings-auto-read`. The
server holds a built-in library of the warning families the bridge posts, each judged as a whole
message by its author and shape together: the owner's Settings choice first, then the channel
provider's `coding_agent_user_ids`, and no guess at all on Slack. A real reply posted under a
warning line, an approval request, a watcher alarm, a classed transcript trace and anybody quoting
a warning all stay unread. On the page a warning is dimmed, folded with the read messages and
skipped by autoplay in either direction, and *Not noise* brings one back. Everything an agent
reads keeps it, though, labelled read, because a warning is useful information where a
placeholder is nothing. A warning too long for one post splits, and only its first piece carries
the tag, so a split cleared draft's lead and/or quoted chunks may stay unread.

What "read" means here, concretely: `/count`
and `/digest` skip placeholders and say how many; the agent's `digest_channel`, `read_page` and
`count_messages` leave placeholders out and say so, and `find_message` never offers one as a match; read-aloud neither prepares it nor relays it into a
call; and the page dims it, gives it no unread treatment, and hides it under *Hide read*. A tap on a
placeholder still reads it aloud — an explicit request is not noise. `/inbox` holds only read marks
and counts no messages, so it has nothing to skip.

**A false positive is rescued per message.** *Not noise* on a dimmed row records that one message
on the server (`POST /api/v1/channels/{id}/not-noise`); the rule goes on catching the placeholders
it is right about.

**Only the owner edits the rules.** `PUT /api/v1/noise-rules` takes the write token, and — for the
`#39 channel-alias` reason — there is no MCP tool for either route: a model that could add a rule
could hide messages from the person it reports to. With no store configured the default rule still
applies and an edit is refused; with a store that is failing, nothing is treated as noise, because
a failure should show more rather than hide more.

This is this app's own read state, like Done. The source chat service's read cursor is not moved,
and the upstream-read route is not involved.

### System messages

`#3469 system-messages-page`, the page's half of `#3453 vibe-talk-system-messages`. This app
sometimes talks in a channel on its own business — a weekly thread asking what a term means here,
and the answers that come back. That isn't news, and it isn't noise either, which is why it stands
beside the rules above rather than inside them: a placeholder counts as read, while infrastructure
carries no read state at all. The server alone classes its own threads and leaves the whole thread
out by default, rows and counts alike, on every surface that lists or counts a channel.

**Show system messages**, in Settings under Messages, asks for the thread back where it stands. The
choice is synced (`vibe-talk.voice.show-system-messages`, off unless it says `"1"`) rather than
kept per device, since it decides how messages are shown, and the page translates it into
`include_system=true` on its flagged reads and stream attaches, omitting the flag while it's off.
Nothing was archived in the meantime, so a week later the whole exchange is there, in Main, All,
the thread list, the picker and search.

**Toggling isn't a refresh.** Hidden, the server never sent the rows, so there's nothing on the
page to unhide; shown, every cover was drawn over them. Moving the switch — here, or on another
device the sync hears from — therefore drops what a read proved (covers, cursors, held contexts,
search walks), purges the canon explicitly where it's hiding, and reads the
channel again from no cover. A read already on the wire belongs to the old state, so the central
client discards its answer, success or failure alike, and asks again under a bound of that
replacement's own: a late answer of a flagged read can't put hidden rows back, or keep shown ones
out. An open transcript day goes synchronously before its re-read, timer and cursor included,
and a pin write already on the wire is judged by the state standing when its answer lands.
System rows never enter the message cache in either state, and the UI record strips a system
thread's summary as it writes, keeping only the id, which together make showing them a real
refetch by construction. Drafts, bookmarks, hues and your own Done aren't touched, and
Discuss, the Daily summary and Documents don't move, since their exclusion isn't the toggle's to
undo; a summary says how much it left out instead.

**Shown, it's marked in words and nothing else changes.** A System chip stands in the meta line,
beside Pinned's, with the server's kind in its tooltip, and the row keeps full strength because
dimming already means read. It isn't unread, so row counts follow the rows while unread never
includes it — no count, card count, picker badge, arrival chip, `n` or Shift+arrow, Unread chip
or autoplay sweep in either direction wants it, in a plain channel as readily as a threaded one,
and the toggle itself invents no arrival — and it isn't read, so Fold read leaves it standing and
there's no Done to give it: `e`, a swipe and Through here leave it alone, while Shift+O
folds it without marking it. You can still tap one to hear it, since an explicit request is yours,
and hearing it whole doesn't grey it. Replying in such a thread surfaces it as ordinary work for
good, because then it's yours too. A transcript day's reference to a definition answer wears the
same chip, and its card folds back with Close rather than Done, since it never dismissed anything.
Hide read isn't in the mode cycle any more (`#1168 read-toggle-two-way` loads a saved Hide as
Fold), so there's no live hiding for this traffic to be kept from; the read predicates answer
"not read" all the same, which is what a mode coming back would meet.

A link to a thread the server positively says holds nothing here shows the channel instead, with
the reason on the status line. The route names a hidden thread in its notice — a system thread,
with the switch that opens it, or a transcript, with where it opens — and the page relays that,
while a deleted one and one that never existed keep the plainer words, since that answer can't
tell those apart. Rows already drawn end the check at once, so a cached thread reading slowly
behind its rows doesn't hold a message link standing on screen, and an ordinary thread this
device has never cached still opens by id, since not yet known isn't gone.

**An older server says so.** The switch is live only where client-config reports
`system_messages_supported`; otherwise it stands disabled and unticked, with its reason beside it,
rather than promising a clear feed a server that can't class its own threads hasn't given you. The
kept choice survives and comes back where the server can act on it — but upgrade and restart the
server before its clients all the same, since the flagged CLI tools refuse a server without the
capability outright (0.40.0's changelog entry says why).

`make -C vibe-talk system-messages-browser` runs the whole thing against the real server, which
classes a genuine weekly thread from its title: the server's own answers first, hidden without the
flag and stamped with it, then the page hidden by default, shown from Messages where it stands,
hidden whole and refetched, and an older server's disabled switch. `SCREENSHOTS=dir` keeps the
phone and desktop stills in both themes, the switch and the shown thread in each, with BUILD.txt.

### Pinned messages

The owner asked for "our own concept of 'pin message'": a message to find again later. **Pin
message** is in every row's ⋯ menu, after **Copy text**; a pinned row says **Pinned** in a gold
chip beside its time and carries a gold edge on its right. With the search bar open, the pin
button beside the magnifying glass turns on the **Pinned** filter: the list becomes this channel's
pinned messages and nothing else, in the order they were sent, whatever view — Main, All, a
thread — is underneath and whether or not they are Done. Search text still narrows it, and
closing the search bar turns it off with the text. `#206 pin-message`.

**These are this app's pins.** They are kept by this server, so they outlast a restart and show
on every device signed in to it. The source chat service's own pinned messages are not read, and
pinning here pins nothing there. There is no MCP tool for any of it, for the `#39 channel-alias`
reason: the list is the owner's, not the voice agent's.

**A pin keeps a snapshot** of its message — author, text up to 2,000 characters, time, and the
thread it is in — so a pin older than anything the page has loaded is still shown, and opened in its
thread, from that alone; the chip on such a row says it is the kept copy. Wherever the message
itself is loaded, the page shows it instead, edits included.

**Bounded per channel.** A channel keeps at most 100 pins. Pinning one more unpins the channel's
OLDEST pin — oldest by when it was pinned — in the same write, and the page says so; it never
refuses the pin you just made. Pins are not covered by `retain_days`, because an age limit would
unpin a message you pinned in order to keep it; `DELETE /api/v1/storage` erases them.

**Kept current by the reads that already happen.** Every channel read, the incremental refresh's
deltas included, carries the pins' `revision`, and the page reads the list again only when that
changed — entering a channel, after a pin made here, and when another device pinned or unpinned
something. A pin made while the page knows it is offline is refused with a sentence, not queued.

### Pulling the channel down, and the other end of the same container

This came out of a real report — the channel found hours out of date: *"especially when I swipe up
on this view and it shows me something very stale."* The staleness itself was already fixed — the view re-reads on
entry and polls every forty-five seconds while it is up — and that covers being stale *and
waiting*. It gives no way to say **refresh, now**. `#68 pull-to-refresh`.

**The contention is the whole design question**, because pull-down-at-the-top and
load-older-on-scroll-up are the two ends of one scrolling element. The rule is two sentences, and
it has to be two, because the obvious one-sentence version leaves the gesture unreachable on
exactly the channels that need it:

1. **A finger on the glass suspends the automatic step back.** Deferred, never dropped — it is
   taken the moment the finger lifts, so `#65 scrollback-paging` stays automatic rather than
   becoming a button.
2. **The pull is measured from where the list ran out**, not from where the finger landed. An
   overscroll begins at the edge, so the pixels spent reaching the top are scrolling and only the
   ones after it are a pull.

So the reader has one continuous motion for each meaning: drag up through the history and the list
scrolls (lift within `OLDER_TRIGGER_PX` of the top and the deferred step fires, and the walk back
continues); drag down until the list runs out and keep going, and the extra travel past the edge
is the pull. `overscroll-behavior: contain` is what leaves that overscroll to this page instead of
letting the browser reload the whole application under it.

**The one-sentence version was wrong, and it shipped.** Judging the gesture by the scroll position
at `touchstart` reads well — "the list is already at its top, so this drag is an overscroll" — and
it describes a state a reader on a paged channel can never be in: arriving at the top fires the
step back, the anchored prepend puts them at a positive offset again, and so `scrollTop === 0`
never holds until the whole history has been walked. The feature existed only on channels short
enough not to need it. Rule 2 is what replaces that reading while keeping what it got right: a
flick started a little below the top runs the list out within a frame, so the first `touchmove`
already reports zero — anchoring at the edge means that flick has travelled nothing yet, where
judging it from where the finger *is* would turn ordinary scrolling into a refresh.

Two more rules keep the features out of each other's way: a step already **in flight** refuses to
arm a pull (its answer is about to prepend content above the viewport), and an **armed** pull drops
the deferred step rather than taking it on release — the reader asked for the newest end, and
answering with more history is answering the opposite question.

A pull is also **one finger going down**. A drag whose sideways travel exceeds its vertical travel
is refused for the rest of the touch (the platform's own edge-swipe carries tens of pixels of
downward drift), and a second finger landing mid-gesture refuses it too rather than re-reading
`touches[0]` and silently restarting the measurement from wherever finger one has reached.

**It says what it is doing, and then what it found.** *Pull to refresh* while dragging, *Release to
refresh* once past the threshold — before the finger lifts, so the gesture can still be abandoned —
and *Refreshing…* while the read is out. Then one line: *refreshed — something new had arrived*, or
*refreshed — nothing new since the last read*. A refresh that finds nothing must not look like a
refresh that never happened.

**A pull goes to the newest message; the button keeps your place.** That difference is deliberate:
a pull is made *at the top of the history* asking for what is new, and keeping your place there
means staying at the oldest thing loaded. **Refresh** (`#refresh-discord`) is pressed from wherever
you are reading, so it keeps you there — and it stays, because a desktop has no gesture and a
keyboard reaches a button.

### One channel row at a time, and one look for it

A long channel is a wall of blocks, and the row the reader is on is picked out: its surface turns
`--row-hover`, its edge and a ring take the accent, its controls come up to full contrast, and a
dimmed row comes back to full strength.

That row used to be lit two ways, by `:hover` under the mouse and by the focus when the keyboard
selected a message, and on a desk the two parted: a message lit by the mouse, then ↓, left two
messages lit, with nothing to say which one Enter would open (`#239 single-selection`). So the mouse
and the keys move **one** selection per list, and the selection is the only thing that lights a row:
`data-selected`, on one row of the page at most, drawn the same whoever chose it.

- A key that moves the selection takes it from wherever the mouse put it.
- A real mouse move over a row selects that row. The focus goes with it when the focus was on a
  list, on nothing, or on a control a click focused: a click on Summarise or Show read leaves the
  focus on the button with no ring, and if it stayed there Enter would press the button again while
  the message lit waited. The focus never leaves a box being typed in, a picker, an open ⋯ menu, or
  a control Tab reached (one drawn with its ring), whose reader is working by keyboard. A move is
  real only when the pointer itself moved: a list scrolled under a still pointer, by a key or by a
  message arriving, takes nothing.
- A click selects too. A tap on a touch screen selects **silently**: no focus, nothing lit. A touch
  screen has no hover, and a row lit by a tap could never be put out, which is the property the
  first version of this treatment (`#56 message-hover-highlight`) was built around. No row has a
  `:hover` rule any more, so no phone can get one. A touch screen keeps the tint it always had on a
  row whose control a finger focused, and so does a touch laptop, which answers the pointer queries
  as a desk does: `data-input="touch"` on the root element, from a tap until the mouse moves or a key
  is pressed, gives it the same tint.
- The row a reply's arrow or circle jumps to becomes the selection. Its flash is on the message every
  key now acts on, and goes out when the selection moves on.
- In two columns each column keeps its own selection, and only the column in use draws its one.
  Moving the mouse into the other column takes the selection, and the keys, there.

What a pointer still lights inside the lists (the disc behind a reply's arrow, the circle's halo) is
behind `@media (hover: hover) and (pointer: fine)`, and held back while the keys are in use:
`data-input="keys"` on the root element from any key (Escape out of the search too, which the field
handles itself) until the mouse really moves.

The row's actionable child is the reply control, and selecting the row picks that out too. It is not
*revealed* by hover the way Discord's row actions are: the standing rule on this page is that a
control which cannot act is absent, so a control that can act must not be invisible.

Contrast is the real deliverable here and no test can judge it, which is why `20-discord-hover`
sits beside `10-discord-view` in the screenshot set: the pair is the with-and-without evidence, and
it was reviewed in both schemes because a tint that reads on white can vanish on `#1d2026`.
`tests/keyboard_browser.py` counts the rows Chromium draws lit while a real mouse and real keys take
turns, and requires one.

**Selected and read is ringed grey** (`#245 done-feedback`). A read message comes back to the lit
surface and full strength when it is selected, so it is easy to read again, and a lit read message
used to look exactly like a lit unread one: marking the selected message Done with `e`, whose
selection then moves on to the next unread message, changed nothing the eye could find. So the ring
says which it is, by one rule wherever a row is selected: a **solid** ring in the accent for unread, a
**dashed**, lighter grey one for read (Done, your own when that setting is on, or noise), on the same
lit surface. Dashed and not merely grey because in the light scheme the grey ink and the blue are both
dark and differ only a little in hue; the light scheme's read ring has its own lighter grey that still
stands at 3:1 against the lit surface. The moment of marking is drawn on the row that was marked,
though the selection has left it: its ring turns from the solid accent to the dashed grey over a
quarter of a second while the row fades to the read look, holds for most of a second, then lets go.
The Done button, a swipe, `e`, Shift+E and Done through here (on the row it was asked from) all draw it, and
every way back ends it at once: a Done the server refused, the Undo chip, `z`, the row's own button,
or another device putting the message back — a row drawn unread never wears the grey ring. It is an
animation from the selected look rather than a transition, because on a threaded channel a Done
redraws the row as a new element; under `prefers-reduced-motion` the grey ring and the read look
arrive at once. The way back is the Undo chip that was already there, which now names the message it
would put back (`Undo “seeded: filed two issues…”`, or `Undo Done (12)` after Done through here)
where the row of chips has room for a name. On a phone it says only **Undo**: beside Newest,
Summaries and Expand all at 412 pixels the name gave way to one letter, `Undo “B…”`, which names
nothing. So a row of chips narrower than 30rem (every phone, and a desk's column dragged narrow)
draws the plain word, and wider the chip shows at least a dozen characters of the name, grows into
what the row has spare, and cuts the rest short with its own ellipsis inside the quotation marks.
Either way the tooltip and a screen reader have the whole name.

**The chips never stand on the message box.** They float over the foot of the list, and the
channel's message box is the last thing in it, so as the list scrolled the box and its Send passed
under them — the Undo chip stood on Send in the 412-pixel captures, the list a little short of its
end. Now the chips stand no lower than the box's top edge: scrolled up they float at the foot of the
list as before, and as the box comes up the screen they stand on it and rise with it, the way a
sticky row does, and the status pill and the pull's report rise with them. At the very end they stand
in the room the box keeps for them above itself, between the last message and the box. A channel too
short to scroll, whose box ends above the strip they float in, leaves them at the foot, where they
cover nothing (lifted over it they stood on its last rows and the menus those open). The call's
message box keeps its room under itself, where the status pill it speaks on at every turn floats.

`tests/done_feedback_browser.py` reads both rings, their contrast in both schemes and the running
animation by computed style in Chromium, takes an Undo inside the hold, measures the row of chips at
360 and 412 pixels (a plain Undo, taking no line a bare one did not) and at 1280 (named, on one line),
and at all three walks the list up from its end a few pixels at a time through the whole message box,
requiring that no chip and no status pill ever meets the box or its Send; `53-done-feedback`
photographs the moment.

### Replying from the page

`POST /api/v1/channels/{id}/reply` existed from the start and, until now, had exactly one caller:
the voice agent. So a reply typed by hand did not exist, and nothing could tell an answered message
from an unanswered one — Discord records a `message_reference` only for replies made through the
affordance.

Every raw message in the channel view now carries a **Reply** control, and it opens a screen of its
own rather than a box wedged under the list: the message being answered has to stay legible while
you write, and on a phone a text field beneath a scrolling list means the keyboard covers both.
Three decisions worth stating, because the issue left them open:

- **The posted reply is appended, not re-fetched.** The server hands back the `Message` Discord
  accepted, which is better evidence than a later read — and a refetch replaces every child of the
  log, which would destroy the anchor the reader's position is measured against.
- **Drafts are per message**, and mirrored to `localStorage` with the same read-after-write check
  the token uses. One global draft would silently hand what you wrote about one message to a reply
  to a different one.
- **A send that fails changes nothing.** The text stays in the box, the reason appears beside it,
  the reader stays on the screen, and — because posting is not the call — a live conversation is
  untouched.

**Reply opens in the list, under the message and its replies** (`#410 inline-reply-editor`). The
owner, 2026-10-21: "When I press 'reply' on a message inside a thread in two column view, I see a reply
box pop up AT THE BOTTOM. But I STILL see the other 'inline' reply box at the bottom of the thread
message series ... Why don't we move the 'Reply' box to also be an inline box and NOT show two at once."
There is no reply screen any more (it was `#51 reply-view`, `#200 reply-context` and `#247
reply-continuity`, and in two columns `#277 reply-in-column` put its box at the foot of the column).
Reply, Quote reply, a row's Draft and a failed reply's Edit, pressed on a row of Main, All, a thread
(across the window or on the right), the rows unpacked under the Threads view's cards or the Pinned
filter, open the reply's box in that list, in one column or two, on a phone as on a desk:

- **Under the message and the replies it already has.** In All they are gathered under it on the bridge
  **N replies** draws; in Main and in a thread the replies that point at it come up the same way; on a
  thread's first message in Main its thread's replies are drawn under it as rows of Main, on the
  bridge, for as long as they are gathered. A thread's own first message has the whole thread under it
  already, so its box goes at the thread's end. The box goes under the last of them, or under the
  message where it has none, with the later messages below it.
- **The same box as the one at the foot of the list**, with its **Grow** (one choice for every box),
  its **Send**, Enter and Ctrl+Enter as Settings has them, Ctrl+S and `m` to go back to it, and Esc and
  **Cancel** to put it down. Who it answers and the id the answer goes to are on the line above it, and
  the line under it says where it posts, a new thread or a thread not known yet included.
- **One box at a time.** While the reply is open, the list's own box ("Message the main channel…" or
  "Reply in this thread…") is hidden, in both columns; Send and Cancel bring it back, and Reply on
  another message moves the one box there. The words in each are kept apart: the reply's as that
  message's draft, the list's per channel and thread.
- **Nothing jumps.** The message stays where it was on the screen as its replies gather under it, and
  the list moves only where the box would be under its foot, by as little as shows the whole box; a
  message (or its replies) taller than the room above the box goes up, its top a scroll up to read. Cancel and Esc put the box away and the replies back
  in time order, moving nothing else. Send leaves the replies gathered, so the reply joins them when it
  lands, and leaves the reader where they are, or at the foot of the list if they were at its foot.
- **It follows its row.** The box is drawn under its row by the stylesheet (anchor positioning), the row
  keeping room under itself as tall as the box, so it stays under it through a fold, a read run, an
  older page or a live message above it, and a resize.
- **Sent, its row stays where the box was** (`#467 inline-send-in-place`). The owner: "the little
  'Sending..' box, the one that would show Retry if it fails, jumps back down to the BOTTOM, not where
  the compose box was." A reply sent from the box in the list is drawn under the same row, saying how it
  goes ("Sending…", "Posting part 2 of 3…", or "Not sent" with Retry, Edit and Dismiss), in whichever list
  of either column draws that message, until the reply itself is drawn, and the status line says where
  its Retry is. Drawn by the same anchor positioning, its row keeping room for it. A message sent from the
  box at the foot keeps its row at the foot.
- **A reply starts its thread at once** (`#466 reply-promotes-thread`). Where a reply is a thread reply
  (Slack), the message it answers reads as that thread's root the moment the reply is sent: its tag says
  Thread(1) in the thread's colour, the Threads view has a card for the thread, and the thread shows the
  reply on its way. All of it comes from the outbox, nothing is written into the message's own copy, and
  a reply that was not sent keeps it, with Retry, until it is dismissed. The page's own post is not
  taken away by a read that does not carry it yet, for ten minutes, unless it hears that the post was
  removed (an interim rule until the server says how new each copy is).

A column that changes under an open reply (another channel, thread or view) puts it away as a draft; so
do Ctrl+1 to Ctrl+3 pressed while it is open, while Ctrl+4, two columns already, leaves it open (`#281
view-keys`). A window narrowed from two columns to one while a reply is open keeps it open in the one
column where its message is drawn there, the words and the focus with it; where it is not (the reply
was in a thread on the right and the column left is Main), it is kept as a draft and opens again, with
its words, as soon as its message is on screen.

Because Send leaves you where you were, a reply that does not go would otherwise be invisible: its
outbox row, with Retry, is down at the column's foot. So the status line says so — "Your
reply was not sent. Retry is at the foot of the left column.", or "may not have been posted" where
delivery is unconfirmed, and a screen reader hears it — and that column's Newest chip reads **Reply not
sent** (or **Reply unconfirmed**) in the outbox's orange until you have been down to the row; pressing
it takes you there. A reply the page will send again by itself (offline, or after a provider's blip
where retrying cannot post twice) is said to be waiting, and the chip changes only if it finally
fails. Esc on the other column's list acts on that column and leaves the reply alone.
`make -C vibe-talk inline-reply-browser` measures all of this in Chromium at 1280x800 in two columns and
one and at 393x852, a refused reply and two columns collapsing included, and `make -C vibe-talk
reply-continuity-browser` that the message does not move, at three text sizes and through a resize.

### Enter sends, in every message box, until you say otherwise

Enter used to mean three things. The channel's box (and so a thread's, which is the same box) sent on
Enter, the call's box sent on any Enter, and the reply screen's box had no rule at all, so Enter
there was a new line and sending meant reaching for the mouse. One handler now decides for all of
them, and **Settings → Typing → Enter to send** decides what it decides:

| | Enter | Shift+Enter | Ctrl+Enter / Cmd+Enter |
|---|---|---|---|
| **On** (the default) | sends | new line | sends |
| **Off** | new line | new line | sends |

Ctrl+Enter and Cmd+Enter send either way, so turning the switch off never leaves a box without a
key that sends. Under the switch, the hint names that key in the words on your own keyboard: Cmd on
an Apple one (from `navigator.platform`), Ctrl elsewhere. The platform only picks the words; both
keys send everywhere. An input method that is still composing a word (`isComposing`, or keyCode 229)
keeps its Enter, because there Enter accepts the word. The call's box is a single line, so with the
switch off its Enter does nothing rather than being handed to the browser, which would submit the
page. One press is one send: the repeats of a held key never send, and where the press itself sends,
they type no new lines either.

The choice is stored on this device under `vibe-talk.voice.enter-sends`, like the page's other
settings. Nothing is added to the boxes for it, so a phone screen loses no space (a desk's box has
the Grow checkbox beside Send, below, which a phone does not draw). Instead each
box's `enterkeyhint` follows the switch, which is what the phone keyboard's return key shows: a send
arrow when Enter sends, a return arrow when it starts a new line.

### The message box can grow, on a desk

`#340 composer-grow-box`. The owner, on a desk: pasting a long message left the message box tiny,
while the room left of Send was empty. That room now holds a **Grow** checkbox, in the channel's box,
the call's box and the right column's box. Ticked, the box grows with what you type or paste, up to
about 60% of the window's height; beyond that it scrolls inside, so Send stays on screen. While you
type in a growing box, its Send is kept in view in the list; a box that grows without the focus (a
draft put back) moves nothing under you. Tick Grow after pasting, at the foot of the list, and the
box grows with you kept at the foot, Send and the checkbox on screen; a little above the foot, the
checkbox stays where it was under the pointer, and Send with it, as the box grows above them, in
Safari and Firefox on a Mac too, where a click ticks the checkbox without focusing it. With the
checkbox scrolled out of view (given the focus, then Space), ticking it moves nothing. An empty box
rests at the height it always had.

- **Off by default.** One choice for all three boxes, stored on this device under
  `vibe-talk.voice.composer-grow` (`1` on, `0` off; absent means off and is not written down).
- **Desktop only.** The checkbox is drawn, and the box grows, only in the desktop layout (a fine
  pointer and a window at least 900px wide); a phone's box is unchanged.
- **A send card wins.** While a send card is up, its one-line box beside Send stays as it was and
  the checkbox is not drawn; the right column's box, which no card touches, still grows.
- **Not the reply box** in this change: it has Cancel beside Send and its own cap in a column.
- **How it grows.** CSS `field-sizing: content` where the browser has it (Chromium does). Where it
  does not (Firefox today), the page measures the box as it changes and sets its height, capped by
  the same rule.

`make -C vibe-talk composer-grow-browser` measures this in a real Chromium at 1280x800, 1920x1080
and a short 1280x600 window, with the checkbox off and on, with the browser's own sizing turned off,
in the right column, in the call's box with its recap line (`#331 resume-on-websocket`) shown
above it, after a reload with a long draft, with Grow ticked by a click or Space after a paste at
the foot of the list, 30 or 40px above it, and from up the list, and by a click that focuses no
checkbox, as Safari and Firefox on a Mac make it, and on a 393x852 phone.

### The keyboard: scrolling, search and Settings

`#224 keyboard-shortcuts`. On a desk, in a browser tab or the installed app, the list on screen
scrolls from the keyboard the way any web page does:

| Key | Does |
|---|---|
| PgUp, PgDn, Space, Shift+Space | Scroll a screenful up or down |
| Home, End | The top of the list, or its newest message |
| Ctrl+Home, Ctrl+End (Cmd on a Mac) | The same from anywhere, a message box included |
| `/` | Open the search with its field ready; pressed again, back to what you typed |
| Ctrl+/ (Cmd+/ on a Mac) | The search wherever the channel's bar can show, whatever holds the focus there: a message box with a draft (no slash is typed), a picker or slider, Settings, Help, Reply (its draft kept), an open menu or the reading-pace popover (closed first); single keys on or off. On sign-in or Welcome, in Documents, or where no list is in sight it does nothing and closes no menu itself; the mode popup still goes, as it does on any chord. While the full-screen glossary covers the page, or an input method is composing, it doesn't act and the browser keeps its default |
| Enter, in the search field | Search older messages, a few pages at a time; the button at the head of the list says Stop meanwhile |
| `,` or Ctrl+, (Cmd+,) | Settings; pressed again, or Esc, back to where you were |
| Esc | Closes a menu, the search or a sheet; leaves Settings, Help, Reply or a thread (one opened from the thread list goes back to it); leaves the thread list for the view it was chosen from; never marks anything read |

These keys did nothing before, and nothing was eating them. A browser scrolls the box that holds
the focus, or else the document, and this page's document never scrolls: the frame is fixed and each
list scrolls inside it. None of those lists could hold the focus, so after a load, after a Back
button, or after a click on anything in the dock the keys went to the document and moved nothing.
Worse, a click on the view switch left the focus on it, so the next Space pressed it again. Each
list can now take the focus (by script and by a click, never as a Tab stop), the list on screen
takes it whenever the screen or the view changes, and a scroll key that arrives from somewhere it
cannot act hands it the focus on the way past. The browser then scrolls at its own distances and
with its own smoothing.

In a message box, Home, End, Space and the arrows are the box's own. PgUp and PgDn page the list
beside the box while the box keeps the focus and the draft, unless the draft is taller than the box,
when they page the draft. Every control in Settings keeps its value the moment it changes, so leaving
Settings, with Back or Esc, is all that saving needs. A key that types a character (`/`, `,`) never
acts while you are typing in a field, and nothing acts while an input method is composing a word.
Ctrl+/ (Cmd+/) does, wherever the channel's bar can show: it is the way to the search from whatever holds the focus there.

`#344 search-shortcut`. The owner: "want reliable cmd-/ for search ... Sometimes just pressing '/'
doesn't work ... prefer it to just be Cmd-/. Currently that pops open help ... map it to Cmd-? (i.e.
Cmd-shift-/)." A bare `/` searches only from the list: right after a send the focus is still in the
message box, where `/` is a slash, and after a channel chosen with the mouse it is on the picker,
where `/` is the picker's type-to-find. The chord has no such focus exceptions, wherever the
channel's bar can show. It is heard at the window in the capture phase, before any other listener
of the page, so nothing on the page can swallow it, and
its browser default is refused wherever dispatch hears it. Dispatch stands
down while the full-screen glossary covers the page, or an input method is
composing, though, and it returns before it swallows anything there, so the
browser keeps the chord. A held chord opens the search once. Where it searches, an
open menu, the pace popover or the prompts tray closes first; a reply open in the list, and a
message's details sheet,
stay open. On sign-in and Welcome, in Settings or Help over either, in
Documents — where the stylesheet hides the channel's bar, and `#3362
documents-search-chord` owns where the chord ought to go instead — and
where no list the bar filters is in sight, or will be when Settings or Help
closes, a list Transcripts covers and Transcripts alone included, there is
nothing this bar may search, so the chord does nothing and closes no menu
itself, though the mode popup still goes, because the selector dismisses
its list on any chord (`#3359 vibe-talk-mode-popup`). The list of keys
moved to `?` and Ctrl+? (Cmd+?,
which is Cmd+Shift+/), and says where Ctrl+/ went.

The chords read the character a key types, so on a layout where `/` takes Shift (Shift+7 on a German
keyboard) Ctrl+Shift+7 is the search. A key typed with AltGr (Ctrl and Alt together on Windows) is
never the search, so a `/` typed that way stays a `/`. Two things could not be checked here: macOS
gives every application's Help menu Cmd+?, and Safari uses Cmd+/ for its status bar, and either may
take the chord before the page sees it. `?` alone and the Help link still open the list of keys, and
`/` and the magnifying glass still open the search.

`make -C vibe-talk search-chord-browser` presses these chords through CDP in a real Chromium at
1280x800: from the message box with a draft, the pace popover, a ⋯ menu, the channel picker,
Settings, Help, the right column, past a listener that stops the key, the box of a reply open in the
list and with single keys off, then on an emulated Mac.

`#1816 vibe-talk-search-history-up-arrow`. The owner: "when I Cmd-/ to pop search I want to press
up and have my previous search terms there." In the search box, Up and Down now cycle through the
searches already run, newest first, like shell history: Enter holds the term (fifty at most, once
each, kept on the device), Up from an empty box recalls the last one, and Down past the newest
gives back whatever was typed before the walk began. Typing ends the walk; Escape closes as it
always did. The owner believed this had been asked before; no earlier issue, comment, plan or
commit asks for it — `#344` above is the nearest, the chord it builds on — so this is its first
tracked form.

`make -C vibe-talk keyboard-browser` presses these keys through CDP `Input.dispatchKeyEvent` in a
real Chromium at 1280x800, so the browser's own default scrolling runs, and measures the list on
screen after each one: on load, after a view switch, in the search, on Settings and in the message
box. Pass `SCREENSHOTS=/tmp/shots` to keep a PNG of each step.

### The keyboard: moving through the messages and acting on them

`#224 keyboard-shortcuts`. On a desk the messages can be read and dealt with without the mouse.
The arrows, or `j` and `k`, move a ring from message to message. The ring is real keyboard focus on
the row, so a screen reader announces the message and its buttons are one Tab away. What a key does
to "the selected message" it does to the one in the ring. **`?`** (or Ctrl+?, Cmd+? on a Mac: Shift+/ with the chord) opens
the full list on the Help screen; the list is generated from the same table the keys are answered
from, so it cannot name a key the page does not answer.

| Key | Does |
|---|---|
| ↓ or `j`, ↑ or `k` | The next or previous message. A message taller than the screen is scrolled through first |
| `n` | The next unread message below |
| Enter or `o` | Open or close the selected message, as a tap does (in Read, read it aloud) |
| Shift+O | Fold the selected message away into a "… read messages …" line and step to the message above, marking it read; pressed again and again it closes up a thread from the bottom, and does nothing on its first message. Enter on the line opens it again (`#480 fold-one-message-key`) |
| Ctrl+O (Cmd+O) | Open the selected message in its chat service, as the ⋯ menu's "Open in …" link does. It was Shift+O until `#480 fold-one-message-key` |
| → | Into the thread of the selected message; in two columns it opens on the right, and the keys go with it |
| ← | Out of a thread, back to the message it was opened from; in two columns, back to Main on the left |
| `[`, `]` | In two columns, the keys to the left column (Main) or the right one (the thread, or its list) |
| Esc | Back (see above). In a message box with text in it, the first Esc leaves the box and keeps the draft; on the channel or thread picker, back to the messages |
| Ctrl+[, Ctrl+] (Cmd on a Mac) | Back to where you were before, and forward again, in every view: Main, All, the thread list, two columns, a thread, Settings, Help (see below) |
| Home, End | The top of the list or its newest message, and select it |
| `e`, or Ctrl+E (Cmd+E) | Done or not Done; marked Done, the ring moves on to the next unread below. The chord does it from a message box or the search too, where `e` is typed: on the message the keys act on, the box keeping the focus and the draft (on a Mac, Ctrl+E in a box is the box's own end of line, so there it is Cmd+E) |
| Shift+E | Read and collapse: the selected message marked Done, as `e` marks it, and read in the chat service too where it can be, as a sent reply marks what it answers; then folded, the ring staying on it — under Fold read, on the "… read messages …" line of a run it joins; under Hide read, on the next message, as it goes. Never puts a message back |
| `z`, or Ctrl+Z (Cmd+Z) | Undo the newest thing that can still be taken back — a Done, a send dismissed from the outbox, or a bookmark taken away — whichever was done last, as its Undo chip does; pressed again, the next one, while its chip is still up. In a message box or the search, Ctrl+Z stays the browser's undo of what was typed |
| Shift+B | Put the bookmark just above the selected message; on the message right under it, take it away |
| `r`, `p`, `s`, `.`, `i` | Reply, pin, read aloud, the ⋯ menu, the message details |
| Ctrl+C (Cmd+C), `c` or `y` | Copy the highlighted message, all of its text as written; on a thread card, its first message. With text selected, the text (`c`, `y` and Ctrl+C alike); in a text box, Ctrl+C is the box's copy as ever (see below) |
| Ctrl+0 (Cmd+0 on a Mac) | The voice (call) view, as the mode popup goes there — from anywhere, a message box or the search included |
| Ctrl+5 or Ctrl+9, Ctrl+7 (Cmd on a Mac) | Documents, and Transcripts (`#3359 vibe-talk-mode-popup`). The button at the lower right opens the same modes as a checked list, and nothing changes until a row is chosen |
| Ctrl+1, Ctrl+2, Ctrl+3, Ctrl+4 (Cmd on a Mac) | Main, All, the thread list, two columns — from anywhere, a message box or the search included. The bare `1`, `2`, `3` are retired |
| `u`, `^` | In the Thread list, Packed or Unpacked; `^` packs the thread of the selected card or message into its card (`#440 thread-card-pack-toggle`) |
| `h` | Show read, Fold read, Hide read, in turn, as the button in the bar does, in every view, the Threads view's cards included; the status line says which (`#432 read-mode-unify`) |
| Shift+P, Shift+L | The Pinned and Links filters |
| `;`, `:`; Ctrl+;, Ctrl+: (Cmd on a Mac) | The long messages, a step a press: expand all, then the unread open and the read folded, then collapse all, and round again; `:` goes the other way. The chords do the same from anywhere, a message box or the search included. See below |
| `b` | Back to the bookmark, with the message under it selected |
| `m` | Write to the channel (or the thread you are in); on Reply, the reply; in the call view, to the agent |
| Ctrl+S (Cmd+S) | The same box, wherever one waits: typing in the search, on a button, a thread card, Settings, Help or the thread list too. In two columns, the box of the column you are in, or of the one with the selected message; Main's from the thread cards. It never changes the view when the view has a box: in the thread list with **Main channel** on, the box at the foot of the cards. The browser's "Save page" doesn't open, except while the full-screen glossary covers the page, or an input method is composing, when the chord doesn't act and the browser keeps its default |
| Ctrl+Enter (Cmd+Enter) | In a message box, send; outside a text field and off a link, the message box wherever one waits, as Ctrl+S |
| ↑ in the empty message box | Select the newest message |
| Alt+↓, Alt+↑ (Option on a Mac) | The next or previous channel |
| Ctrl+K (Cmd+K) | Choose a channel; once chosen, the keys are back on the messages |

`#295 shift-e-read-collapse`. **Shift+E reads and collapses the selected message**. It is marked read
as a reply you send marks what it answers (`#300 reply-marks-read`, above): Done exactly as its Done
button and `e` mark it (the same write to the server, the same Undo, and the bookmark slides the same
way), and then, once the server has that Done, read in the chat service too where vibe-talk can move
the service's own read marker and that marker covers no more than the channel — the marker moved
through the message, never backward and asked only once, as a reply's mark is. A Done that fails asks
the service nothing. On a channel whose service has no such marker, on one that is one thread of a
larger space, or where the service cannot say what its marker covers, the message is marked Done
here only. Undo (the chip or `z`) takes back the Done here and leaves the chat service's read marker
where it is: vibe-talk never moves that marker back. It is also folded as its fold control folds it, the fold kept by message id through the
redraw that follows. In a thread or in the right column it is the message selected there.

It only ever marks: on a message already Done it folds it and puts nothing back, and writes no second
Done. It still asks for the chat service's half, the same mark a reply makes, because that Done may
have come from `e`, the Done button or a swipe, which leave the service's marker where it was, or from
an earlier Shift+E the service refused for a while. Where vibe-talk has moved the marker through that
message or a later one already (a reply, *Through here*, an earlier Shift+E), the server answers from
its own record and asks the service nothing, so pressing Shift+E again does not ask the service again.
That record is kept in memory: after the server restarts, the first such mark asks the service once,
and the service's own check keeps its marker from moving back. A message shows as Done the moment it
is marked, before the server has saved it; Shift+E pressed while that Done is still being saved (the
key twice in quick succession, or just after `e` or the Done button) waits for it, and asks the service
only once it is saved. If that Done fails, Shift+E asks the service nothing and says nothing of a read:
the row is unread again and the error says why.

The ring stays on the message, and the list does not move under you: with the message's head on screen
the rows above it stay put and the rows below close up; with its head scrolled off the top, its foot
stays where it was (or, for a message taller than the screen read part way through, its head comes to
the top). The read modes act on it as on any Done: under **Fold read** a message that joins a run
of read messages goes into it at once, and the ring goes to the run's *… read messages …* line (a read
message alone between unread ones stays shown, the ring on it); under **Hide read** the message goes,
and the ring moves on to the next message shown.

The status line says where it was marked, for example *Marked read here and in Google Chat, and
collapsed.* or *Marked read here, not in Slack, and collapsed.*, with the reason after a colon where
there is one (the service refused or was slow, or its marker covers more than the channel). A short
message, which has no fold, is only marked, and the line leaves out *and collapsed*. On a message
already Done it begins *Already read here*: *Already read here and in Google Chat, and collapsed.*
where the service's marker was through it already, *Already read here; now marked read in Google Chat
too, and collapsed.* where Shift+E moved it, and *Already read here, not in* the service where it was
not asked or did not take it.

Shift+E used to be *Done through here*: this message and every one above it. One accidental press
turned a detailed read history into everything read, so that act **has no key at all** now. It is
only the ⋯ menu's **Through here** item under *Mark read*, with the Undo chip (and `z`) after it as
before. *Clear the backlog* under Hide read has never had a key either. Where it also moves the chat
service's marker, it does so only once every message it covers is Done with its Done saved: a row drawn
Done by a Done still on its way is waited for, as is an **Undo** pressed meanwhile, and if a Done it
covers is refused or put back the marker is not moved, and the status line says so (`#327
done-races-remaining`). No Chromium check presses **Through here**; the page suite covers it.

`make -C vibe-talk keyboard-browser` presses Shift+E in Chromium on an opened long message and
measures that only that message was written Done, then asked of the chat service once (`after_reply`),
and folded, with nothing on screen moving; that pressed again it writes no second Done and its mark is
answered by the server's record without reaching the service; and that `e` asks the chat service
nothing.

A click on a message selects it without a ring, so the next key starts there. PgUp, PgDn and Space
stay the browser's, and once the page comes to rest the ring moves to the first message shown whole.
A key about one message never acts on a message scrolled out of sight: it brings the ring to the
first message showing instead, and the next press acts on that. The selection is kept by message id
for each list, so a refresh that redraws the rows puts the ring back on the same message.

The keys that type a character (letters, digits, `/`, `,`, `?` and the rest) never act while you
are typing in a box, and can be turned off under **Settings → Keyboard → Single-key shortcuts**,
which is on by default (WCAG 2.1.4). The arrows, Esc, Enter, PgUp/PgDn, Home/End and the Ctrl or Cmd
chords stay on. The choice is stored on this device under `vibe-talk.voice.single-keys`. Esc never
marks anything read, no key starts a call, and the call's view takes no message keys. The buttons
that have a key carry `aria-keyshortcuts`. Browser history is not used yet, so the browser's Back
still leaves the page.

Ctrl and Cmd both work for every chord on every platform (the owner asked for Ctrl+S on his Mac),
with one exception: in a text field on a Mac, Ctrl and a letter that macOS uses for text editing
(Ctrl+K deletes to the end of the line, Ctrl+A and Ctrl+E go to its ends, and the rest) belong to the
field. There, Cmd+K chooses a channel. Ctrl+S is not one of those keys, so on a Mac too it goes to
the message box wherever one waits.

`#248 composer-key`. Ctrl+S (Cmd+S) opened the search from `#224 keyboard-shortcuts` until the owner
asked for it to do what it does in other chat clients: "When I'm using keyboard, I want to jump to text
entry and start typing." It now goes to the box `m` goes to (the channel's, the thread's you are in,
the reply's while one is open in the list, or on the call's view the agent's box under the transcript),
wherever one waits and whatever holds the focus there, including while you are typing in the search;
it leaves Settings or Help first where a box waits behind them. Going to
the agent's box starts nothing: a conversation starts only when you send. Ctrl+Enter (Cmd+Enter) does the same outside a text field and off a link;
in a message box it sends, as before, while in another text field — the search included, where Ctrl+S would go to the box — it stays the field's, and on a link it stays the browser's new tab. Held down where it does go to a waiting box, it leaves the
draft there unsent: its repeats arrive in the box, and a repeat never sends. Neither write chord acts while the full-screen glossary covers the page, or an input method is composing, because dispatch stands down before it swallows anything there, so the browser keeps Ctrl+S's default. The search keeps `/` and
the magnifying glass, and Ctrl+/ (Cmd+/) wherever its bar can show since `#344 search-shortcut`; the Help list
says where Ctrl+S went.

`#403 composer-key-global`. The owner found Cmd+S "selective" in two columns: it did nothing from
the right column's thread cards or from the thread list. Now it works from either column and the thread list, wherever a box waits. In two columns it goes to the box of the column the focus is in.
With the focus in neither column (on the bar, or on the page itself) it goes to the box of the column with the selected message.
From the thread cards, which have no box, it goes to Main's. With a reply open, it goes to the reply's box, the one box drawn. The
thread list is left first, as Settings and Help are where a box waits behind them, for the view it was chosen from, but only where it has no box of its own:
`#422 composer-key-stay` states the rule for every view, that the chord never changes the view when the view on screen has a
box. With **Main channel** on (`#419 threads-view-main-messages`) the main channel's box is the last card, and Ctrl+S goes to
it (or to a reply open among the cards) and the thread list stays. Where no box waits at all —
Documents, sign-in or Welcome, or a reply among cards Transcripts covers (`#3359
vibe-talk-mode-popup`) — the chord decides that before it closes anything and leaves Settings or Help
standing, Ctrl+Enter keeping its browser default without a screen changed for it. A resize behind either
screen is judged by the layout closing it will show, as the search judges it: widened, the covered cards
come back beside Transcripts and the chord writes in their reply, while narrowed beside a day it writes
at Transcripts' foot, because a pending reply reopens only on a list in sight that draws its message. Escape
from that empty foot box closes Transcripts and gives the reply the cards back where they draw it; with
**Main channel** off they don't, so it goes on waiting rather than reopening in Main behind the thread
list, and turning Main channel on or bringing two columns back is what restores it. Only an empty
channel or side box the reply will really hide lets go of the keys, so a reply with nowhere in sight to go
doesn't blur a box still in sight, and Discuss's follow-up keeps them either way. Words still holding the
keys keep their box, while a box the reader already left doesn't: the first Escape leaves it for the list
and the second returns the reply over its kept draft. Every layout that settles asks once, so Escape to
Main gives a waiting reply back at once rather than leaving it for a poll, while Voice, Documents and
Ctrl+1 to Ctrl+3 put it down for good. Every way into a thread keeps it waiting through the transition
and asks in the thread that drew — the picker, a card in either layout, a badge, a sent transcript card's
chip, the list's own Escape — since no list on the way may dock it first, Main redrawn in sight as Pinned
clears or the thread list goes included; a place key or a link holds it through the whole arrival, whose
preliminary way back is itself a settled layout and whose two columns restore the remembered side thread
on the way to another thread or the cards, because the holds nest and only the outermost destination
asks. Two columns ask once the layout stands, a window too narrow to move it included, and the right
column's X takes only a reply open under its thread, not one waiting for a different one. Leaving a
thread asks at once too, rather than leaving All's held rows for a poll to revive it. The chord is
heard at the window before any element's own listener, as the search's is, so where dispatch hears it no listener on the page
can keep it from a box that waits or let the browser's Save page open; the glossary and composition stand-down above comes first. `make -C vibe-talk
composer-key-browser` presses it through CDP in a real Chromium at 1280x800: from a thread card, the
right and left columns' selected messages, the search glass, the page body, the search field, both
boxes with a draft, and the thread list.

### Back and Forward

`#423 back-key-consistency`. The owner found Cmd+[ went back from the thread list to Main but did
nothing in the other views. On a Mac Cmd+[ is the browser's own Back, which vibe-talk gives a history
entry only for what is open over a view (`#304 back-gesture-in-app`: the thread list, a thread, the
right column's thread, a reply, Settings, Help, a menu), never for a switch between views. Now
**Ctrl+[ (Cmd+[) goes back, and Ctrl+] (Cmd+]) forward**, from anywhere, through the places you have
been on the channel since choosing it: the screen (the channel, Settings, Help) and, on the channel,
the view (Main, All, the thread list, two columns) with the thread open in it, across the window or on
the right. Every move to a new place, by any control, is noted after the place you are at and drops
the places ahead of it, as a browser does; Back and Forward move along them. Something open over a place
that closes onto it (Esc, the ×, the browser's Back) is a step back, as Ctrl+[ would have been, so Ctrl+[
after Esc goes where Esc would go next and Ctrl+] opens again what closed. With nothing noted behind (just
after a reload, or another channel opened on the thread list), Back closes what is open over the view as
Esc does. A place that cannot be
shown any more (a thread gone, two columns in a window too narrow) is passed over. An open menu is
closed first, and by Back a reply open in a list (its words kept as a draft). At either end the key
says so and stays: it never leaves the app. Another channel starts afresh; on the call's view the keys
say they have nothing to do.

The thread list's old Back is the rule's special case, where the place before is the one under what is
open: Back from a thread opened from the list goes to the list, from the list to the view it was chosen
from, from the right column's thread to its cards, from Settings and Help to where you opened them,
each by the same close Esc uses. The browser's own Back (its button, Alt+Left, a mouse button) and a
phone's back gesture keep their `#304` meaning, closing what is open and then leaving the app, so a
phone reader is never walked back through every view switch first. The page takes Ctrl/Cmd+[ and ]
before any element's own listener, as it does Ctrl+S; the bare `[` and `]` still move between the two
columns. `make -C vibe-talk threads-polish-browser` walks it in a real Chromium at 1280x800 and 393x852.
`make -C vibe-talk pack-still-browser` walks a card packed and unpacked in place (`#459
pack-keeps-card-still`, `#460 pack-gap-slide`) frame by frame in a real Chromium at 1280x800 and 393x852.

### Copying the highlighted message

`#296 copy-highlighted-message`. The owner asked for a keystroke that copies the highlighted message
without first selecting its text. **Ctrl+C (Cmd+C on a Mac) with nothing selected copies the message
highlighted in the list**: the selection the keys or the mouse made in Main, All, a thread, the right
column or the thread list. A thread card copies its thread's first message. A bare **`c`** or **`y`**
does the same outside the text boxes, and is turned off with the other single-key shortcuts
(`#538 c-key-copy`, the owner: "if the text entry box is not highlighted and I press the C key, I would
like that to just copy, to be even lazier than pressing Command-C"; `c` went to the message box before,
which is `m` now).

- **What is copied** is the message as written: its raw text, every message of a combined row in order,
  the same as the ⋯ menu's Copy text. A summarised row copies the message, not its summary, and a folded
  row copies all of it, not the opening lines it shows. Messages carry no attachments of their own here
  (a Slack file is a line of the text, linked to its page in Slack), and every link a message has is
  in its text, so its addresses are copied with it. Beside the plain text goes a rich flavour, the
  body as the page renders it, for editors that paste formatting.
- **Where the browser keeps its copy**: with any text selected on the page, Ctrl+C copies that text, as
  it always has, and so do `c` and `y`, so neither copies the message in place of a selection you made;
  with the focus in a text box (the message boxes, the search) it is the box's copy, and `c` and `y` are
  typed. With no message highlighted, including after a tap on a touch screen, which selects without
  lighting anything, Ctrl+C is the browser's, and `c` and `y` copy nothing and say so in the status line.
- **How it is said**: the status pill says "Copied message.", read out politely to a screen reader. It
  floats over the list, so nothing moves under the reader.

The page answers the `copy` event the browser's own copy fires (Chromium fires it for Ctrl+C with
nothing selected, and a Mac's Edit menu for Cmd+C), and writes the clipboard from it, so no permission is
asked for. Where no such event comes, as for `y`, it asks for one with `execCommand("copy")`, and
failing that uses the Clipboard API or a hidden text box. Cmd+Shift+C (Ctrl+Shift+C) was set aside
because Chrome keeps it for the DevTools element picker. `make -C vibe-talk copy-message-browser`
presses the keys in a real Chromium at 1280x800, on Linux and in a tab emulating a Mac, and on a
412x915 phone with a hardware keyboard, and reads the clipboard back after each press.

### `;` and `:` step the long messages round

`#301 semicolon-expand-cycle`. `;` and `:` were Expand all and Collapse all. Now `;` steps the list
round three ways of showing its long messages, a step a press, and `:` steps it round the other way:

1. **Expanded all**: every long message drawn whole.
2. **Expanded unread, collapsed read**: the unread ones whole and the read ones folded, so what is
   left to read is all there and what has been dealt with takes three lines.
3. **Collapsed all**: every long message folded to its first lines.

Then back to the first. What the keys fold is what the **Expand all** and **Collapse all** chips fold,
and the chips stay: the long messages of the list on screen, each folded to its opening lines, or under
**Summaries** to its summary. Not the thread cards, which stay three lines but for the one
highlighted, and not the runs of read messages behind their lines under Fold read, which `h` and a
tap open. Read is the one rule Hide read and Fold read use: a row is read when every message it
stands for is Done, read automatically, or your own (with that setting on).

**Each list keeps its own step**, for as long as the page is open: Main, All, a thread, the Pinned list
and the right column's thread are each stepped on from where that list was left, whatever you have
opened or folded by hand since. The first press in a list goes to the first step its way round — `;`
to Expanded all and `:` to Collapsed all, as the two keys did before — unless that would change
nothing, when it goes on round to the first step that does: the second, or the third when the second
would change nothing either. So a first `;` in a list already all open folds the read messages, or,
with none of them read, collapses all; a first `:` in a list already all folded opens the unread, or,
with every one read, expands all. No first press does nothing. The chips count as steps: after
**Collapse all** the next `;` expands all, and after **Expand all** it opens the unread and folds the
read. The bare keys work wherever the page's single keys do (never while you are typing in a box), in
either column in two columns, on the list the keys are in; in the call's view they do nothing.

**Ctrl+; and Ctrl+: (Cmd+; and Cmd+: on a Mac) do the same from anywhere.** The owner asked for the
chord "so it works more reliably irrespective of what's highlighted or where the cursor is". `:` is
Shift+`;`, so Cmd+: is Cmd+Shift+;. As chords they act while you are typing in a message box or the
search, where the bare keys are typed, and type nothing there; they stay on when the single-key
shortcuts are turned off; and a chord held down is one step. Pressed in a message box, they step the
list that box belongs to: the channel's box steps Main (or All, or the thread, whatever the left column
shows), the right column's box steps its thread. The search belongs to neither column, so from there
they step the column the keys moved last. Settings, Help, Reply and the call's view have no long
messages to step, and leave the chord to the browser.

Chrome on a Mac has Cmd+; and Cmd+: in its own menus: Edit → Spelling and Grammar → Check Document Now
and Show Spelling and Grammar. They are not among the shortcuts Chrome keeps for itself: in Chromium's
source (`chrome/browser/ui/cocoa/main_menu_builder.mm`, `chrome/browser/global_keyboard_shortcuts_mac.mm`)
they are plain Cocoa menu actions rather than browser commands, and Chrome sends a page every key
equivalent that is not a reserved browser command before its menu sees it. The page takes the chord,
so the spell check never runs in the message box. Off a Mac, Chrome's own table of shortcuts
(`chrome/browser/ui/accelerator_table.cc`) has nothing on Ctrl+; or Ctrl+:. All of this was read from
Chromium's source; the chord has not yet been pressed in Chrome on a real Mac.

**The message you are on stays where it is, as far as the list allows.** The selected message while
any of it shows, or else the first message showing, keeps its place on the screen through a step, at
the newest line too: everything opening under it does not take the list to its new end. It is then
held there as a filter change holds its message — the chips changing height, a message arriving and the
right column's keeping of a reader at its foot leave it alone — until you scroll or act in the list.
Where it does not stay put:

- **Near the end of the list, folding what is under it.** At or near the newest line, a step that folds
  the message you are on, or messages below it, can leave too little below it to keep it there. The
  browser scrolls no further than the end of the list, so the end stays at the foot of the screen and
  your message comes down by as much as the list came up short: from the newest line, by the height
  folded away below its top (less, if the list ends up shorter than the screen). It is held where it
  lands. Near the top of the list, folding what is above it moves it up the same way.
- **A message you were reading down into.** When the message kept is one whose top had scrolled off
  above the screen, and folding it would leave none of it showing where it stood, it is not kept out of
  sight: the list scrolls back to put its first lines at the top of the list, under the floating line
  where there is one (as far as the list's ends allow), and it is held there instead.
- **A chord pressed in a message box.** Ctrl+; or Ctrl+: (Cmd on a Mac) pressed in the channel's
  message box, or the right column's, while that box shows, keeps the box where it is instead, so the
  box you are typing in, your draft and the focus stay in front of you; the messages open and fold
  above it. The box is the last thing in its list, so a box at the end of the list stays at the end,
  and the list then follows its end as it does for a reader on the newest line. The message you were on
  may go off the top of the screen; it stays selected. With the box scrolled out of sight, or from the
  search, the message you are on is the one kept.

A list with nothing long in it says so.

The status line says each step for a moment — "Long messages: all expanded", "Long messages: unread
expanded, read collapsed", "Long messages: all collapsed" — and a screen reader hears it politely. They
said "Expanded unread, collapsed read" and the like until `#432 read-mode-unify`: read as the read mode's
notice, they sent the owner looking for run lines these keys never draw (that is Fold read, key `h`). Building this found that a view the page
held, shown again, came back with its long messages missing from what the chips counted, so after a
visit to Main the chips offered nothing over All's folded messages; the chips and the keys now read
the folds from the rows on screen.

`tests/fold_steps_browser.py` (DAG step `fold-steps-browser`, `make -C vibe-talk fold-steps-browser`)
presses the real keys in Chromium at a 1280x800 desk: `;` four times and `:` three times in one column,
each step judged by whether each message's text overflows its box, with the status line read, and the
selected message sampled at every frame for 0.8 s after each press, which must not move it by more than
a pixel; then `;` at the newest line; then, from the channel's message box at the end of the list with
a draft in it, a `;` typed into the draft that steps nothing, and Ctrl+;, Cmd+; and Ctrl+: that step,
the focus and the draft left as they were and the box itself shown whole and within a pixel of where it
was at every frame for 0.8 s (against the page before this rule, Ctrl+; moved the box's top from 568px
to 1063px down a list 750px tall, out of sight); then in two columns, the right column's thread at its foot, `;` and `;` and a `:` that opens
only what is under the reader, Main untouched, `;` in Main, the right column untouched, and Ctrl+; in
the right column's box, which steps that column's thread, leaves Main alone, and holds that box where
it is. The page suite holds the rest: the chords from the search, with the single-key shortcuts off,
held down, on Settings and the call's view, the first press that goes on to the third step, and a
chord in a box scrolled out of sight or pressed on the list, which keeps the message you are on.

### The reading bookmark

`#240 reading-bookmark`. Catching up on a long backlog means keeping your place while you answer
things further down. Each channel has **one bookmark**: a line in the accent colour across the list,
with the word *Bookmark* in it, drawn just above one message.

- **Shift+B** puts it above the selected message, moving it from wherever it was. Pressed on the
  message right under the line, it takes the bookmark away. The row's ⋯ menu and its press-and-hold
  details offer the same, as *Bookmark above* or *Remove bookmark*. Setting it marks nothing Done.
- **`b`** goes back to it (`m`, the key of the place marker it replaced, went to it too until it became
  the message box's key, `#538 c-key-copy`): the line at the top of
  the list and the message under it selected. The **Bookmark** chip, directly right of *Newest*,
  does the same, and is shown only while the line is off the screen, its arrow pointing toward it.
  A bookmark older than what is loaded is reached by reading older pages, as a reply's arrow is.
- **Not among the thread cards** (`#584 thread-view-bookmark-chip`). Over the thread list, and on a
  card or a message unpacked under one, `b`, Shift+B and the ⋯ item say *No bookmarks in thread view.*
  and move nothing: the line is drawn between messages of Main and All, and a card is a thread. `b`
  used to work in Main, out of sight behind the list, and said *Back at your bookmark*.
- **Reply, then `b`.** Sending a reply goes to the newest message as it always has; the chip and `b`
  bring you back to where you were reading. The message you answered is Done once the reply is sent,
  so a line right above it slides on past it, as below.
- **It advances with your Done, and with nothing else.** A Done (`e`, the Done button, a swipe, a
  message read aloud to its end, or a reply you sent to it) on the message right under the line
  slides the line down past messages already Done to the next one still to read, the one `e` selects
  next; below the newest message when everything after it is Done. Shift+E marks one message as `e`
  does, and moves the line the same way. *Done through here* (the ⋯ menu) at
  or below the line lands it below that message. Undo puts it back. New messages, putting a message
  back, and reads never move it. A Done in a thread view slides along the thread's rows, but never
  past a message of Main's still to read: the line then goes above that message, where Main's reader
  left off.
- **A long Done through here** goes out in batches of up to 1,000. If a later batch fails, what the
  server took stays Done (and is what Undo puts back), and only the rest is shown unread again.
- **Kept on the server**, so it follows you between your phone and your desk: every channel read
  carries it, and a move made on the other device shows at this page's next read. Moving it from a
  Done is conditional on the revision the page last heard, so it can never undo a move made on the
  other device meanwhile. `GET`/`PUT`/`DELETE /api/v1/channels/{id}/bookmark` (read scope to see,
  write scope to change; `if_revision` answers 409 with where the bookmark is now). The anchor's
  `timestamp` must be an RFC 3339 instant, such as `2026-10-12T12:00:00Z`, because a page places
  the line by it where its list does not hold the message. There is no MCP tool for it. The device's
  saved copy of a channel keeps the bookmark too, so a page opened offline still draws the line.

Where the line is drawn: in Main and All above the first message shown at or after its message (a
thread reply is placed in Main by its time), in a thread only when its message is in that thread,
and not in the thread list, the Pinned or Links filters, or while a search is choosing messages.
Under Fold read or Hide read it drops to the next message shown, since everything it passes is
read. Without threads, Hide read is the server's to-do list, which leaves read messages out: there
a bookmark older than every message shown goes above the first one when the list's window reaches
its message (the to-do answer's `window_from`), and draws nothing when it is older than the window.
A combined row is one box, so the line goes above the row holding any message at or after the
bookmark, never inside it. In two columns the left column draws it, and the right column only on its
thread.

`make -C vibe-talk bookmark-browser` walks this in a real Chromium at 1280x800 and 412x915: set,
scroll away, jump back, reply, jump back again, and a Done advancing the line, measuring where the
line and the chip are drawn. Pass `SCREENSHOTS=/tmp/shots` to keep a PNG of each step.

### Two ways a channel row can already have been dealt with, and only one of them hides it

`#84 reply-aware-dismissal` lands the two follow-ups `#50 todo-view` named for itself — the **swipe**, and the
**derived "replied" signal** that needed a reply reference on the server's `Message`.

`#50` filters the channel on **dismissal**: declared by the reader, recorded on the server, with an
undo and a bulk clear behind it. That stays exactly as it was, and it is still the only filter.
`#66` adds the other half:

| State | Where it comes from | What it does |
|---|---|---|
| **Dismissed** | *declared* by the reader, held on the server | removes the row from the To do list |
| **Replied** | *derived* — some **loaded** message points at this one | dims the row; never hides it |

**`#50` left one question open** — "nothing in this file has to decide what happens when derived and
declared disagree" — and landing the derived half is what forces the answer. **They never meet**,
because they drive different affordances. Declared decides what is in the *list*: dismissing is an
act with an undo behind it, so it may remove a row. Derived decides how a row is *drawn*: replying
dims, and that is all. An observation must not make messages disappear, and this observation admits
it is incomplete.

**That incompleteness is the reason for the split, not a caveat bolted onto it.** Discord records a
reply only on the *answering* message — there is no field at all on the message being answered — so
the server carries the raw pointer (`Message::reply_to`, deliberately not a `has_replies` boolean,
which could only ever have meant "within this fetch window" while being read as more) and the page
derives the rest from what is loaded. A reply further back than the reader has walked is invisible,
so a row can be dimmed *later* than it should have been, never earlier. Being late to dim costs
nothing; being late to **hide** would lose a message.

The derivation is **one pass over the whole list after every mutation**, never a decision taken when
a row is built. Rows arrive from three places, and "has this been answered" is a fact about the
*set*: an answer can arrive in the next poll, and a step backwards can reveal the question a loaded
answer belongs to.

**The swipe drives the same dismissal the Done button does** — one act, one record, one undo. That
ordering was `#50`'s condition for a gesture layer at all, and it still holds: the gesture is a
second way in, never the only one, and a horizontal *mouse* drag is left alone because that is how
a person selects the text of a message they want to quote.

Replying from the page closes the loop on the spot: the reply carries a `message_reference`, so what
it answers dims immediately rather than at the next forty-five-second re-read, and once the reply is
sent the message it answers is marked Done through the Done button's own act (`#256
reply-marks-read`) — and, since `#300 reply-marks-read`, read at the provider where it can be, as is
the root of a thread the first reply written in it starts.

### Settings is controls; Help is the paragraphs that used to be in the way

The settings screen had become a document with switches buried in it. Every knob carried two or
three paragraphs explaining itself — all of them worth having, none of them worth reading again on
the way to a checkbox — and on a desktop browser the whole thing ran the full width of the window,
which puts a checkbox at one end of a metre of desk and its label at the other.

So it is two screens now. **Settings is controls and labels**: each group is a bordered card with at
most one short line of orientation and a `?`. **Help holds the prose**, and every `?` opens the
matching entry. Nothing was deleted, and that is the part that makes the split survivable — the
paragraph about the switch you are looking at is still exactly one tap away, which is the only
reason moving it is an improvement rather than a filing cabinet.

Three things follow from that, and each is asserted rather than trusted:

- **The link is checked in both directions.** A settings group that links to an entry which does not
  exist fails; so does an entry nothing links to. The script's `HELP_TOPICS` must equal the markup's
  `data-help` set, so a new group cannot ship with a `?` that does nothing.
- **No paragraph on the settings screen may exceed a budget.** That is the measurable form of the
  complaint, and without it the prose creeps back one sentence at a time.
- **The disclosures are still disclosures.** The tests that guard what resuming and the relay cost
  now assert the control and its summary on Settings *and* the full text in the matching Help
  entry *and* the `?` that reaches it. A test that only looked at Help would pass just as well if
  nothing linked to it.

Both screens are held to a **fixed 34rem column** — not `var(--reading-width)`; on a wide desktop
window Settings' sections are tiled into several such columns (`#345 settings-multi-column`, below). That variable is the
reader's choice about the transcript, and dragging the transcript wider has no business reflowing a
form; a form's comfortable width is a property of the form. The desktop block had deliberately
exempted these two screens ("they are forms rather than reading, and giving them a column is a
separate judgement nobody has made yet"); this is that judgement.

**Five sections, not twenty-two cards** (`#271 settings-groups`). With every group its own card, the
screen read as two dozen separate decisions of equal weight, and the owner could not find the switch
that lets the voice agent send without asking — it was a card called "Voice" near the bottom. So
the groups sit as rows inside a handful of sections, and each section is the card:

| Section | Holds |
|---|---|
| **Voice agent** | Sending (ask before the agent sends — first, where it is looked for), Instructions, Resuming, Arriving messages during a call, Reading full messages in channel view, Canned prompts, Microphone, and the provider's console link |
| **Messages** | Your own messages, Mark-read automatically, Show system messages, Combining messages, Rich headers, Recently dismissed |
| **Channels** | the per-channel box: rename, hide from the picker, remove, add, browse, clear unread upstream — for one channel, or for all of them (`#349 channel-settings-all`) — and Who is who for the channel chosen (`#402 who-is-who-channel-box`); with several chat services, a Service picker first (`#355 provider-grouped-channels`); under the box, the removed channels, folded (`#401 hidden-channels-fold`) |
| **Screen and keys** | Text size, Reading width, Control bar, Opening links, Message loading, Typing, Keyboard |
| **Storage and connection** | Stored conversations, Saved messages on this server (the message cache's switch, its Erase and what it holds; shown only to the write token, and only when client-config carries `message_cache` — `#208 persistent-cache`), Token, Connection status |

A section's title is an `h2` a size up; a group inside it keeps its own small `h3` heading and its
`?`, with a rule above it. No control, `?` or id changed; only where each one sits. The page suite
holds the section list and which groups each section holds.

**Message loading: how eagerly a channel loads, on this device** (`#2862
vibe-talk-windowed-lists-setting`). Messages load incrementally: opening a channel reads one page of 50
and shows it, older pages are read only as the reader scrolls back, and a view keeps a small window of
its newest messages, letting the oldest go past it (`#2427`), with a far-back stretch kept as its own
island (`#2426`). There is one loading strategy; the old "Windowed lists" switch went with `#2426` R1.
**Settings → Screen and keys → Message loading** sets how eager that one strategy is, as three sets of
numbers (web/src/core/settings/loading.ts):

| Choice | Rows kept, phone / desk | Next older page read | A gap between stretches fills from |
|---|---|---|---|
| Lazy | 100 / 100 | at the top (80 px) | 200 px beyond the screen |
| Balanced (the default) | 150 / 200 | at the top (80 px) | 600 px beyond the screen |
| Eager | 300 / 500 | 1,200 px (phone) or 1,600 px (desk) before the top | 1,200 or 1,600 px beyond the screen |

Balanced is what the page did before the choice existed. Eager reads ahead only once the reader has
left the newest: at the newest the newest window is trimmed back, and a read-ahead there would take
back what the next arrival lets go of. The choice is the device key `vibe-talk.voice.message-loading`
(`lazy`, `balanced` or `eager`; anything else reads as Balanced), kept on the device and never synced,
since what a long list costs depends on the device. The hand override `vibe-talk.voice.resident-rows`,
when above 0, still sets the row counts. A new choice applies without a reload, from the next read,
arrival or scroll.

**Every way a message is read out is in Voice agent, together** (`#332
settings-voice-agent-section`). Resuming (a new call is told what was said), **Arriving messages
during a call** (a message arriving during a call; the group was called Live messages until `#347
settings-prose`), and **Reading full messages in channel view** — the picker between Agent audio and
Device voice that used to be a group called "Message audio" in Messages — sit one after another, in
that order, and Tab goes through them in that order too, each `?` before the control it is about. The
picker kept its ids, and the phone-or-cloud button on the bar is still the same setting.

**How messages are said is information, not a setting, so it is not on Settings.** It was a group
holding one paragraph and no control: which arm of the server's rewrite for the ear this deployment
is in (`speakable.enabled`). That line opens Help's entry, reached since `#347 settings-prose` by one
short link under the reading picker, in the owner's words **How messages are pre-processed for
speech** — the entry's title too. It replaced a small `?` beside each setting the entry explains. The
link keeps the id `help-link-speech-prep`, so `HELP_TOPICS` wires it like every `?`, and the page
suite holds every `?` in the markup to that list, so a `?` that does nothing cannot ship.

**A state line is one short sentence.** The lines under Resuming and Live messages had grown into
paragraphs — the budget settings, what adapter push cannot vouch for, what off on the server means
for the channel view. Each is now the state and the one number that matters ("The last call was
resumed IN PART: 3 earlier lines did not fit."), held by the page suite to 80 characters in every
state, at most two lines on a phone; the clauses they dropped are in the entry their group's `?`
opens. The one clause kept is the push caveat — "listening, but the adapter's health is not
checked" — because "listening" alone would read as a claim about the adapter.
`60-settings-voice-agent` photographs the three together at 393x852, 1280x800 and 1920x1080.

**No implementation prose, and the one-line descriptions are tooltips** (`#347 settings-prose`). The
owner, 2026-10-18: take out text about how the server works — his example was the line saying live
updates came by adapter push over the server stream — and make each one-line description "the hover
tooltip of the (?) and of the subsection title", with the `?` still opening the full entry. So:

- How live updates reach this page (polling every N seconds, or adapter push; attached to the stream
  or retrying) is the last line of **Connection status**, the readout at the foot of the screen, and
  no longer the head of a setting's group. The line and its states are unchanged.
- **Arriving messages during a call** is the group's title, with only its drop-down under it; the
  drop-down is named by the title (`aria-labelledby`).
- A group's line of orientation ("Same author, within five seconds. Turn it off to see the raw
  rows.") is not drawn: it is the `title` of the group's heading and of its `?`, word for word the
  same; a section's own line is its title's tooltip. Every `?` has one, so "What this does" is gone.
  What is still drawn is what changes (state lines), what a field is described by, and the warning
  beside Clear unread, which is the whole decision.
- *Read automatically* is **Mark-read automatically**, the owner's name for it: it marks a message
  read, it does not read it out. Its Help entry carries the same name.
- "Car audio: use Agent audio." is gone; what it meant — Agent audio plays as ordinary audio, so a
  car's speakers carry it, where Device voice is the device's own speech — is the reading group's
  tooltip and is said in Help.

The page suite holds each of these to the markup with a negative control for each, and
`63-settings-prose` photographs the Messages section with no line of description under a heading at
393x852, 1280x800 and 1920x1080. Tooltips are a mouse's: on a phone the `?` is the way in, as before.

**Who is who left the channel box** (`#349 channel-settings-all`; put back by `#402
who-is-who-channel-box`, below). The owner asked for "the
who-is-who part" out of the per-channel box, whose picker now offers All channels, which no list of
speakers can follow. It moved to **Messages**, beside the other settings about how messages are
drawn, rather than going: it is the one way to name a coding agent where the server will not guess
one (a Slack channel, or a deployment that names its agents), and the choices already made are kept
in this browser and keep applying. It follows the channel being **read**, which its first line names,
and is still one channel's census, so a bot that only speaks somewhere else cannot spoil the guess.
`64-channel-settings-all` photographs the box on All channels, Clear unread Mixed across two
channels, at 393x852, 1280x800 and 1920x1080.

**Who is who is back in the channel box** (`#402 who-is-who-channel-box`). The owner, 2026-10-21:
"it should stay under the channel section along with everything that varies depending on selecting
the channel in the drop down". It sits at the foot of the box again, under Clear unread, and lists
the speakers of the channel the box's picker is on, redrawn whenever the picker changes; reading
another channel does not move it. On **All channels** (or a service's **All Slack channels**) it says
"Pick one channel to see who is who." instead of listing anyone. A choice still follows the account
into every channel it speaks in, and choices made while it was under Messages are kept.

**The hidden channels are folded at the foot** (`#401 hidden-channels-fold`). The owner, 2026-10-21:
the list of hidden channels "should stay at the bottom of that pane and be collapsed by default", as
it sat in the middle of the box and redrew around him as he switched channels. It is now the last
group of the Channels section, after the box: a fold like every other on Settings (folded on each
load, kept as left while the page is open, opened by Expand all), headed **Removed channels (3)** since `#3418 hide-channel` took "hidden" for the picker, with
how many it holds, and gone while there are none. Nothing in it depends on the box's channel, so a
picker change neither redraws nor opens it. `make channel-box-browser` checks both in real Chromium at
1280x800 and 393x852: the fold is the last thing drawn in the section, opening it moves nothing above
it, a picker change leaves it folded, and Show again works inside it.

**Several chat services: the service first** (`#355 provider-grouped-channels`). The owner,
2026-10-18: "under the Channels setting ... drop-down for Service=Slack/etc and then within that a
list of subscribed channels". Where client-config describes two or more providers, the channel box
starts with a **Service** picker in their configuration order, in place of the "Chat service" line.
Under it, a line says what that service does here: how new messages arrive, whether it has threads,
whether a channel is added by link (and browsed) or by id, and whether unread can be cleared there.
The channel picker lists only that service's channels; **Add a channel** sends that service's key
with the link or the id, and the form asks for whichever the service takes, with "Let this app post
here" for an id; **Browse channels** is offered only where the service registers and lists channels,
and asks the server for that service's channels alone; the removed channels are that service's. A
service with no channel on the list says how to add one. A channel whose provider the server no
longer describes (an added channel whose bridge is gone) is reached under a last **Not connected**
entry, shown only while there is one, where it can be renamed and nothing can be added. Another
service closes any open panel and empties the browse list. Settings opens on the service of the channel being read, and coming back
from Help keeps the service chosen. With one service none of this shows and every request is as
before. `72-settings-services` photographs the box on Slack beside a Google Chat channel at 393x852,
1280x800 and 1920x1080, and `make provider-groups-browser` checks in real Chromium, at a desk and a
375px phone, the bar's groups, Alt+Up and Alt+Down across them, a reload, and the Service row inside
the window.

**The channel pickers list a channel without its leading `#`** (`#371 channel-search-hash`). A native
picker finds an option by the first letters of its text as they are typed, so a Slack channel listed
as `#team-builds` was never reached by typing `team`. The '#' says only that it is a Slack channel,
which the service's header or the Service row already says; everywhere else the name keeps it. The
channel browser's search ignores a leading '#' and case at every service (see "Browse channels"
above), and while a read is on its way the line under the box counts its seconds, and after three
says the service can take a while to list its channels. `make channel-search-browser` types `team`
into the real picker and `Builds` and `#ops` into the browser's search in Chromium.

**On a wide desktop window the sections tile into columns** (`#345 settings-multi-column`). The
owner, 2026-10-18: "tile Settings' top-level panes into width-dependent columns, each pane kept whole
and packed, order and focus order unchanged; phone/narrow single column". The five sections that
fold sit in one box, `.settings-panes`, which in the desktop block (`(min-width: 900px) and
(pointer: fine)`) is laid out in CSS columns at least 24rem wide, as many as the window has room for
(two at 900px, three at 1280, four at 1920, inside a 125rem cap), with the row naming the server,
Expand all and Open help above it (`#372 settings-header-layout`, below):

- **Whole**: a section never breaks across two columns (`break-inside: avoid`).
- **Packed**: the columns are balanced, so the sections stack under one another with no gaps. That
  can leave the last column empty: with everything open, Voice agent alone is as tall as two other
  sections, and balancing uses fewer columns than there is room for rather than splitting it.
- **Order and focus order**: the sections fill down a column and on into the next in the markup's
  order, which is the Tab order; nothing reorders them (no `order`, no positive `tabindex`).
- A heading pressed is scrolled back on screen by as little as it takes, since opening or folding a
  section rebalances the columns and can move it.
- A phone, or a window under 900px or without a fine pointer, keeps the one 34rem column.

The page suite holds the rule to the desktop block, the sections to the box in their order, and
nothing to reorder them, with negative controls for each; `70-settings-columns` (everything open)
and `71-settings-columns-folded` (folded, with the real Tab key walked through the titles) check the
columns, each section one box, the packing and the order in Chromium at 393x852, 1280x800 and
1920x1080.

**Every section folds, and so does every group in it** (`#346 settings-collapsible`). The owner,
2026-10-18: "every top-level section collapsible, collapsed by default; its H2 subsections collapsed
too; find-in-page still finds hidden text". So Settings opens as the row naming the server, with
**Expand all** and **Open help** at its end, and five section titles, each folded:

- A section's title, and each group's heading inside it, is a button with a chevron (`aria-expanded`,
  `aria-controls`) over the body it opens. A section opens to its groups' headings, each still
  folded; a group's `?` stays on its heading's line, and Tab goes heading, `?`, controls.
- A folded body is `hidden="until-found"`, not `display: none` (the page's `[hidden]` rule leaves that
  value alone), so the browser's find still searches it, and on a match opens it and the section
  around it, firing `beforematch`, which the page hears to turn the buttons. Chromium does this; a
  browser without `until-found` treats the body as hidden, where the button still opens it but find
  cannot reach it until it is open. Not `<details>`: a summary cannot hold the `?`, nor have one
  beside it that Tab reaches between the heading and the controls.
- Everything is folded on every load, and stays as the reader leaves it while the page is open
  (through Help and back, or out of Settings and in). Expand all opens every fold and then reads
  Fold all. Which of the two it offers is decided by the folds on the page only (`#351
  settings-polish`): Provider, with no console to link to, and the message cache, with none to
  manage, are hidden, and their folds do not count, though both buttons open or fold them with the
  rest. The Server section does not fold: it is one line, the answer to "which server is
  this?", which `#342 settings-server-hostname` put first.
- **One quiet row heads the screen** (`#372 settings-header-layout`). The owner, 2026-10-19, of a
  desktop window: "the machine URL doesn't need to be in a big font!! Expand all certainly doesn't
  need its own line." The host had been the loudest line on the screen, in large bold type wrapping
  in a card of its own, with Expand all alone on a row above the sections and Open help alone on a
  row below them. Now the host is small, ordinary type on one line, whole in its tooltip and still
  plain text to select and copy; where it does not fit, its name is cut with an ellipsis and its
  port, which tells two instances on one host apart, is kept whole. Expand all and Open
  help sit at the end of its row. On a phone, where the three do not fit one line, the two buttons go
  under the host together. Reading order and Tab are the server, Expand all, Open help, then the
  sections. The page suite checks the host's type and the row's markup, with negative controls, and
  `make desktop-layout-browser` measures it in Chromium at 1280x800, 1920x1080 and a 393x852 phone,
  under a host too long for the phone's line: one line, the buttons on the host's row on a desk and
  under it on the phone, the Tab order, and Expand all still turning to Fold all in place.
- `SETTINGS_FOLDS` in `web/voice.js` lists every fold, and the page suite holds it to the markup in
  both directions, with negative controls for a fold out of find's reach, a group that does not
  fold, and the old `[hidden]` rule.

`68-settings-folded` photographs Settings folded, and `69-settings-find-opens` checks in Chromium
that a search for words in a folded group (a link to a text fragment, the same search as the find
bar, which automation cannot drive) opens that group and its section and nothing else, at 393x852,
1280x800 and 1920x1080.

**Two readouts are drawn as data** (`#348 settings-dynamic-lists`). The owner, 2026-10-18:
*Recently dismissed* should be "a fixed-height, user-resizable, scrollable list styled as data (not a
control), with shorter previews", a row opening "a pop-out with the full text and a copy button", and
the connection status should be drawn the same way, "a dark terminal-like panel". So both are a
`.data-panel`: dark and monospaced in either colour scheme.

- Recently dismissed is 11rem tall, scrolls inside itself, and can be dragged taller or shorter
  (`resize: vertical`). A row is where the message was going and how long ago, and **one line** of
  its text, cut with an ellipsis by the stylesheet; the whole text is still in the row, so find-in-page
  has all of it. A screen reader is told the row's name instead (`#351 settings-polish`): where it was
  going, how long ago, and the first line of the text, at most 120 characters of it.
- A row is one button. It opens the pop-out: the whole message, **Copy** (the Clipboard API, falling
  back to a hidden textarea, and saying so when neither works), **Put back** (moved here from the
  row, where a button on every line made the list a column of controls) and **Close**. Escape and the
  phone's back gesture close it before they close Settings, as they close a menu; leaving Settings
  closes it; Close gives the focus back to the row. The list keeps its storage key and its limits.
- The pop-out is a **modal** (`#351 settings-polish`). It dims the whole screen, the top bar with
  its Back and the status pill included, and while it is up the rest of the page is inert: a tap or
  click on the dim reaches nothing behind it, a screen reader lists only the pop-out, and Tab and
  Shift+Tab go round its four controls. Close, Escape or the back gesture closes it. The page still
  scrolls under it. **Put back** gives the focus to the row that took the place of the one put back,
  else to the list, else to the line above it that now says nothing is dismissed.
- The dim is the pop-out's shadow, and Settings' scrolling box clips a shadow like any other
  overflow, so at first it stopped at the box's edges: the top bar stood above it bright, and a tap
  on its Back did nothing while it looked live. What the pop-out makes inert beyond that box and
  beside it, the top bar and the dock, is now dimmed where it stands by the shadow's own depth
  (`filter: brightness(0.55)`, the shadow being `rgb(0 0 0 / 0.45)`). The status pill is left to the
  shadow: it floats over the box from outside it, under the pop-out, so the shadow dims it once.
- The pop-out is drawn over the pill (`z-index` 6 to the pill's 5). For a while the pill was dimmed
  where it stood as well, and the box made a stacking context of its own to keep the shadow off it;
  the box, with the pop-out in it, was then drawn under the pill. Opened low on the screen, the
  pop-out is brought on screen by its foot, where its buttons are and where the pill floats, and the
  inert pill covered Copy, Put back and Close for its six seconds, or for as long as a call was not
  answering.
- Connection status puts each part of the connection detail on its own line, with how live updates
  reach the page (`#347 settings-prose`) last; the banner after a call keeps its one line.

`65-settings-dismissed-list`, `66-settings-dismissed-popout` and `67-settings-connection-panel`
photograph them at 393x852, 1280x800 and 1920x1080; `66-settings-dismissed-popout` also walks the real
Tab key round the pop-out both ways and asks every point of the dim what a tap there would land on.
A hit test skips an inert element, so that says nothing about how the control under the point looks;
the scene also measures every control on screen outside a pop-out, the top bar's Back and the pill's ×
among them, in a screenshot before it opens and one with it up, and each must keep between 0.40 and
0.70 of its brightness: under the dim, once. It then opens the long message with Recently dismissed
low on the screen, so the pop-out comes up at the foot, and photographs it so; there it is drawn with
the pill hidden and with the pill up at its widest, and no pixel inside it may change.

**Connection status moved to the end and gained a word.** It is a readout — what the conversation
is, what audio format it negotiated, why the last one closed — and it was standing at the top of the
screen, in the position a reader arrives at, when what they arrive wanting is a switch. "Connection"
also read as somewhere you configure one.

**Help is folded** (`#246 help-sections`). A `?` used to land in the middle of one long page. Each
entry is now a native `<details>` whose heading is its `<summary>`, all folded, so the screen reads
as a list of headings, and the way in decides which one is open: a settings group's `?` opens its
own entry and folds the rest, every time (entries opened on an earlier visit do not pile up); `?`
and Ctrl+? (Cmd+?) open Keyboard, the list of keys; **Open help** at the head of Settings opens
none. **Expand all** at the top opens every entry and then reads **Fold all**. Because the
disclosure is the browser's own, a heading is a button to a screen reader and to Enter and Space,
and the browser's find (Ctrl+F) still searches folded entries and opens the one it lands in where
the browser supports that: Chromium does (the same mechanism opens a folded entry for a text
fragment, which was checked in Chromium 151), and so does current Firefox; a browser that does not
cannot find text in a folded entry until Expand all. `54-help-sections` photographs Help opened from
a `?`.

### A conversation can end three ways, and they are three different sentences

A WebSocket close is one event, and the page used to have two things to say about it. That is one
too few, and the missing one is the common case on a phone: **put the handset in your pocket
mid-call and iOS suspends the page**, the socket dies, and the page used to greet you on your
return with a red panel saying the connection to the voice agent had FAILED. Nothing had failed.
You switched apps.

`socket.onclose` is now the only classifier, and it distinguishes:

| What happened | What the page says | Dot |
|---|---|---|
| The page was in the background when the socket died | "Paused — the app was in the background." The large control offers **Resume**. | `suspended` |
| Something really broke between this browser and ElevenLabs | The failure panel, unchanged, naming where the fault is | `error` |
| The call ended | What it already said, in words rather than a close code | `ended` |

`socket.onerror` no longer reports anything by itself: it fires *before* the close, and only the
close knows whether the page was hidden. It records the fact and arms a 250 ms timer that the close
cancels — so an error with no close following still reaches the screen, which is what that timer is
for.

**Nothing auto-reconnects.** Returning to a phone that has quietly reopened the microphone and
started a conversation nobody asked for is a worse outcome than the banner this replaces. Resume is
a tap, and it runs the ordinary start path — which mints a **fresh** signed URL every time, so the
"expired credential" case is closed by construction rather than by handling: this page has never
reused one. The clause under the button says so, because "Resume" is the honest word for what the
reader wants and a dishonest word for what the agent gets.

One narrow exception (`#352 voice-reconnect-on-bridge-error`): a `vibe-talk-v1` bridge's `error`
that asks the client to reconnect, during a call whose session has started. The call never ended
from the reader's side, the microphone was never closed, and the bridge asked; the page carries the
call on a new session, minted fresh like any other, at most once a minute and three times a call,
and says so. See "How a call ended".

The suspension test is a **heuristic** and is documented as one: a close within 2.5 s of the page
coming back still counts as part of the suspension, because iOS commonly delivers it on the way
*back* rather than while hidden. Too wide a window would excuse a genuine drop moments after a tab
switch, which is why the page suite carries the negative control both ways — a visible failure must
still raise the banner, and a page with the suspension check removed must fail the suspension test.

### The control bar is a container, and it sits where your thumb is

The gear and the Voice/Discord switch used to be the whole of the header. They are now a **control
bar**: one strip that can sit in either of two homes, and that is built to fill up.

**Bottom is the default, and "bottom" means directly above the big buttons** — not below them,
where small icons would sit under the thumb reaching for Talk, and not pinned to the viewport
floor, which on a real handset put the first word of the status line into the corner curvature and
ate it. Top — under the title, where it used to be — is a setting, kept in `localStorage` under
`vibe-talk.voice.bar-placement` and offered in Settings. There is **one** bar and two mount points,
and the bar's placement (web/src/view/settings `mountBarPlacement`) moves the element between them; two copies would be two gears and two switches
for the page to keep in agreement, which is the defect rather than the layout.

**The bar is declared in the dock in `web/voice.html`**, not created from script, so the default
placement is a fact about the served markup: a page whose JavaScript died still shows the controls
where they belong.

**The gear is at the far left and the switch at the far right**, and that asymmetry is deliberate:
the gear is the control you least want to hit by accident, so it goes furthest from where a
right-handed thumb rests, and the switch — the one you actually flick — goes under it. What holds
them at the two ends is `#bar-pack`, the empty container between them, which takes all the leftover
width. That is also what makes the bar **pack**: buttons added to it scroll sideways rather than
wrapping onto a second row (which would spend the vertical space this is all about) or clipping the
switch off the right-hand edge of a 375px phone, where it could not be tapped at all. The switch is
the widest item in the bar, so that is arithmetic, not a worry.

**With the bar at the bottom the header holds nothing on the main screen, so it is hidden
outright** — the grid row collapses and the transcript grows into it. That is the real estate the
whole change is about; an empty 2.4rem strip across the top of a phone is exactly the rent this
project keeps refusing to pay. The header comes back the moment it has something to say: a title
and a way back on Settings or Reply, or the bar itself when the reader has chosen top.

Members hide **individually**, not the bar as a whole, which is what keeps the gear reachable from
the sign-in screen; the bar hides only when every member is hidden.

### The canned prompts, and the one whose wording had to be weakened

Two questions are worth a button because they are the ones actually asked, every time. **Sumry**
asks the voice agent to summarize; **Blockers** asks it to make the *coding agent* report. They go
out through the same `sendUserMessage` a typed turn does, so the sentence lands in the transcript
as the reader's own words, and a tap with no call open reports itself instead of doing nothing.

**They are in a tray, behind one `Prompts` button**, and the reason is arithmetic rather than
taste: the bar is a single 375px row that was priced to the edge, each prompt cost it a member,
and the list is meant to grow — custom prompts are the next thing. One opener costs one slot
however many prompts it holds. The tray is a **sibling of the pack and a child of the bar**: of
the bar because the bar is what moves between the header mount and the dock mount, and out of the
pack because the pack scrolls sideways and a menu that can scroll out from under its own opener is
not a menu. It is absolutely positioned, so it takes no width from the strip at all, opens upward
in the dock and downward in the header, and wraps rather than scrolling. The budget test reads
"out of flow" **out of the stylesheet** rather than from a list, so a tray that stopped being
absolute starts costing the strip real width on the edit that changed it.

It opens **at idle**, deliberately. With no call the prompts grey out, and a reader has to be able
to see what they are in order to learn why they are dead.

They differ in **weight** — Blockers spends coding-agent work on one tap — and that difference
used to be drawn, in the warm tone an armed Clear uses. **It no longer is**, at the owner's
request: on a desktop screen the warm outline did not read as "this one is expensive", it read as
a warning symbol, as though the button were reporting a fault, and a control that looks broken is
worse than one whose cost is only in its tooltip. The weight now lives in the `title` and in the
Settings text. Neither button asks twice — the issue did not ask for a confirm step, so adding one
is a decision for somebody to make out loud rather than drift into, and the suite records its
absence so it is not mistaken for an oversight.

It is a **list**, not two cases: `CANNED_PROMPTS` in `web/voice.js`, one entry per button, and one
loop that restores each field, saves it, and wires its button. A third canned prompt is one entry
plus one pair of elements in the markup, and the suite asserts there is no third place — a button
id named twice in the script fails, because the second mention is the special case starting.

Each prompt is **editable in Settings** and kept in `localStorage`; emptying a field puts the
default back rather than leaving a button that looks live and does nothing. The defaults are
written into `.value` from script, never typed into the markup: text between the tags of a
`<textarea>` is its child text, not its value, so a default written in HTML would be invisible to
everything that reads the field.

**The Summary prompt is deliberately weaker than the one the issue asked for.** It was filed as
*"Summarize my unread messages from the coding agent since I last messaged them"*, and
`#61 unread-status` established that both halves of that scoping are impossible here. Discord gives
a bot no read state at all — it is a client concept, with no ack route and no read-state field. And
the obvious fallback, *since you last spoke*, is not computable either: the digest has no
identity for you, your own replies through this bridge are posted **as the bot**, the digest drops
the bot/human flag, and the only author signal is a display name anyone can set to anything. A button
whose text claims that scoping would produce confident, wrong summaries — the exact failure this
project already paid for once, when an agent invented a digest. So the shipped default asks for
what the data genuinely provides: *"Summarize the recent messages from the coding agent in this
channel."* The suite pins that it says "recent messages" and says nothing about unread or about
when anyone last spoke. Building the capability — an `owner_id` in config, `author_is_bot` carried
into the digest, `before`/`after` on the Discord client — is a real feature and a separate one; the
research is in `ai_docs/UNREAD_STATUS_20260819.md`. Blockers is unaffected, because it makes no
claim about read state.

### Instructions for the voice agent

`#272 voice-agent-instructions`. Settings → **Voice agent** → **Instructions** holds two of the
owner's own texts for the agent:

* **Additional instructions** — a box of standing instructions added to every call: "call me Sam",
  "keep answers under three sentences". Up to 4,000 characters.
* **Edit the system prompt** — folded under it, because it is long and rarely changed: the base
  prompt itself, `prompts/voice-agent-system.txt`, for him to change. Up to 20,000 characters.
  **Restore the shipped prompt** goes back to the file; it deletes his copy, so the first tap only
  arms it (its word and colour change, as Clear's do) and a second within four seconds acts. His
  copy does not follow a newer shipped prompt; the line under the box names the prompt version it
  was saved against when that is older than the one this server ships.

Each box has its own **Save**, a write-scope `PUT /api/v1/voice-prompt`; nothing is kept until it
is pressed, and saving one box leaves unsaved text in the other alone. Both texts are kept in the
store, so every device and every later call has them, and no MCP tool reaches them: a model that
could rewrite its own instructions could drop the rule about untrusted chat text. They are readable
at read scope, because the assembled prompt is. A server with no store shows them and refuses a
save; a store that cannot be read gives the agent the shipped prompt. The access log records a save
as `voice_prompt event="changed"` with the instructions' length and whether the prompt is edited,
and none of the words.

**Neither text can change what the agent may do.** The section that says whether it can send, and
whether it asks first, is still chosen by the server from the token and the Sending switch, and it
goes after the owner's words — base, then his instructions under a short heading saying they grant
nothing, then that section. The server enforces both whatever the prompt says: a read token cannot
post, and with "Ask me before the voice agent sends" on, `post_reply` only proposes. Taking the
untrusted-text rules out of the base prompt is his choice to make, and Help says what it costs.

**How the words reach the agent** depends on the voice provider, and client-config's `delivery`
says which:

* `profile` — a deployment-managed bridge fetches `GET /api/v1/voice-agent` as each call opens, and
  the prompt there is assembled with both texts, so both reach the next call with no change to the
  bridge.
* `page` — a hosted agent (ElevenLabs) is configured in its vendor's console, and this page opens
  its socket. `GET /api/v1/voice-session` asks the vendor, beside the mint, whether the agent's
  security settings allow a client to override its system prompt
  (`platform_settings.overrides.conversation_config_override.agent.prompt.prompt`), and adds
  `agent_prompt` to the session:
  * allowed — `prompt_override`: the page puts the whole assembled prompt, written for a credential
    that may post and following the Sending switch, on the initiation frame as
    `conversation_config_override.agent.prompt.prompt`. **Whether or not the owner saved anything**:
    with nothing saved it is the shipped prompt, so the agent's send rules follow the switch at its
    next call instead of waiting for a prompt pasted by hand. The prompt in the vendor's console is
    then never used. With only instructions saved, the shipped base replaces the console prompt,
    and the line under Instructions says so;
  * not allowed, not said, or the vendor did not answer within 2.5 seconds —
    `contextual_update`: the agent keeps its console prompt, and the page sends the heading and the
    additional instructions as a `contextual_update` straight after the initiation, before a resumed
    call's record. An edited base prompt cannot reach such an agent;
  * not allowed (or not said, or no answer), with nothing saved or only the base edited —
    `not_sent`: nothing is sent, and the initiation frame is exactly what it always was. The
    session says so all the same, with `override_allowed` as read, so that after the call Settings
    can say the agent kept the prompt in its console, and the warning beside the Sending switch can
    say plainly that the new prompt must be pasted there rather than "only if its provider lets
    this page replace it".

  The vendor's answer is kept for two minutes per agent, so most call starts do not wait on it. A
  failure or a timeout counts as not allowed and is kept for twenty seconds: a deployment where the
  read always fails (a key that can mint a session but not read the agent, or a vendor that keeps
  timing out) waits up to 2.5 seconds and logs a warning once in that time, not at every call
  start, and a vendor that was briefly down is asked again soon after. Two minutes is also how
  long an operator who withdraws the permission at the vendor must wait (or restart the server)
  before the page stops sending an override the agent now refuses.

  The override is sent only when the agent's configuration says it is allowed, because an override
  an agent does not allow is believed to end the conversation rather than be ignored. That belief
  comes from the vendor's documentation and has not been observed from this repository; nor has
  whether a `contextual_update` carries instructions as strongly as a prompt does. After each call
  the line under Instructions says what that call was given — above all when an edited prompt did
  not reach it — from what was saved when the call opened, so a save after the call does not
  change what it says the call was given.

  **The override is always the write token's prompt.** This server cannot see which token the
  operator gave the agent's MCP connection at the vendor, so it hands over the prompt for a
  credential that may post. An agent holding only the read token should not be allowed the
  override: it would be told it may send, and the server would refuse every send it tried. Settings
  says this under Instructions on a hosted deployment, and the QUICKSTART says it where the
  override is allowed.

### Typing is the other way to say something, on the same conversation

Speaking is not always available — a quiet room, a commit hash the transcriber keeps mangling, a
name it will never get right — so the app has a text composer, and it is deliberately **not** a
second mode or a second connection. `{"type": "user_message", "text": "…"}` is a client event on
the conversation socket that is already open, documented by the vendor as processed exactly like
speech. A typed turn and a spoken turn are therefore the same thing to the conversation, they land
in the same transcript, and the agent answers either one out loud. On the provider-neutral
`vibe-talk-v1` protocol the same turn is a `prompt` frame, sent once the spoken turn in progress has
been closed — see "Conversational voice providers" — and still no second connection or mode.

**It is a box at the foot of the call's transcript, and it is always there** (`#241
voice-composer`). The owner: "Type mode on voice agent takes away my Voice/Channel toggle ... I'd
actually like to move over to the same metaphor as the channels view. Can we just have a message
box at the BOTTOM of the scroll history?" So the call's view has the channel's composer — the same
box and the same Send, drawn by the same rule, the last thing in the scrolling list — at idle, in
a typed conversation and in a call alike. Writing changes nothing on the control bar: the
Voice/Channel switch, the gear and the rest of the strip stay where they rest, and so do Talk,
Sound and Hang up under it. While the list is shorter than the screen the box sits at its foot,
where a chat's box is; once the turns fill the screen it is simply the last thing in the list. A
half-typed message survives leaving the screen and a reload, and leaves the box only when it is
sent. The keymap treats it as the text field it is: no single-key shortcut fires in it, and Esc
leaves it for the list with the draft kept.

**No mode of the agent's has to be engaged to type.** During a call a typed turn goes down the
socket that is already open, as above. With **nothing open**, the **first send** starts a typed
conversation (below), holds the message while the conversation opens — the text stays in the box
and Send is disabled, so it cannot go twice — and sends it once the server has **accepted** the
conversation, which is later than the socket opening: at `conversation_initiation_metadata` on the
hosted vendor's protocol (after the initiation frame, and the frame vibe-talk's own client of that
vendor waits for before it writes), and as a `prompt` at `session_started` on `vibe-talk-v1`. Until
then the message is still the reader's: not in the transcript, not "Sent.", and still a saved
draft. Clicking into the box, or writing a draft in it, opens no connection and bills nothing: the
conversation starts belatedly, on the send. A message sent while a spoken call is still starting —
asking for its session or the microphone, or connecting — is held the same way and goes into that
call. **One conversation starts at a time**: while one is starting the big control reads
"Connecting…" and pressing it, or Send, starts no second one. A conversation that fails to open,
or that closes before the server has accepted it, leaves the message in the box, says it did not
go, and sends it nowhere, not into the next call. On `vibe-talk-v1` the protocol does not
say whether a server greets a client that never opens an audio segment, so a typed call does not
wait for a greeting; on a server that does greet, the greeting's `turn_complete` is taken as the
first message's. The transcript is still right, because rows are kept per turn number, and a
message sent while the real reply is arriving waits for it — but one sent in the moment between the
greeting ending and the reply starting would go while the first is still being answered. That is
the page suite's pinned "documented limitation", and since this change it is every typed call's
first message rather than a corner.

**The on-screen keyboard resizes the page.** The frame is a fixed `100dvh` grid with the dock as
its last row, and Chrome on Android by default opens the keyboard over the layout: `100dvh` does
not shrink, the browser pans to the focused box, and the dock — the switch with it — sits under the
keyboard. That was already true of the channel's box. The viewport now carries
`interactive-widget=resizes-content`, which has Chrome lay the page out in what is left above the
keyboard, so the dock rides directly above it with the switch in it and the list, which holds the
box, is what gets shorter. `tests/voice_composer_browser.py` checks it at 412x915 by taking a
keyboard's share of the screen away, which is exactly what that key asks of the browser; headless
Chromium has no keyboard to open. Safari does not read the key yet, so on an iPhone the keyboard
still pans.

`#43 typed-input` first shipped this composer as a row of its own in the dock, which was the
honest way to build and test the send path before there was a bar to put it in, and `#59
text-entry-button` then moved it into the control bar behind a Type toggle that converted the bar
into a text field — which is what took the switch away. Both homes are **deleted**, not left
standing beside the box: two text fields racing to be the one somebody types in is worse than
either.

**Composing pings the agent.** `{"type": "user_activity"}` is documented as resetting the turn
timeout without touching conversation content, and it is sent at most once every thirty seconds
while somebody is typing. That is the direct answer to the complaint that the agent grows impatient
during silence and starts asking whether anyone is still there: a person composing a message is
present, and this is how the connection is told so. The frame carries no content — the suite
asserts it is exactly `{"type":"user_activity"}` — so what is half-typed never leaves the browser.

**Two things about it are unverified, and are written down as unverified rather than as knowledge.**
Whether ElevenLabs echoes a typed `user_message` back as a `user_transcript` is not documented
either way. If it does, the sentence would appear twice — once because the page rendered it when it
was sent, and once when the echo arrived — so a typed turn is remembered for ten seconds and a
matching transcript inside that window is dropped. The window is a guess; settling it costs one
billed `scripts/run.sh --smoke-agent` run, whose `converse()` already sends `user_message`, and
**that run has not been made**. The second is the on-screen keyboard: the dock is a grid row of a
`100dvh` frame, so with `interactive-widget=resizes-content` the box and the dock should ride
above Chrome's on-screen keyboard on Android, but Chromium under Playwright has no soft keyboard:
the browser check simulates the resize the key asks for, and no screenshot in this repository can
prove what a phone's keyboard really does.

**Sound silences the agent's voice by receiving the audio and throwing it away**, and this is the
decision `#43 typed-input` asks to have recorded, because the alternative — renegotiating into a
text-only response mode — is indistinguishable to the reader and very different on the wire. A
text-only mode is settled at initiation: the page sends `conversation_initiation_client_data` once,
in `socket.onopen`, and reads the output format once, out of the initiation metadata. Switching
mid-call therefore means closing the socket and opening a new one, and the vendor documents no way
to resume a conversation — so the agent behind the reconnect would remember nothing, which is
exactly the context Mute exists to preserve. Dropping frames is reversible in the time it takes to
set a boolean; a reconnect is not reversible at all. The only cost is downstream bandwidth on a
socket already carrying microphone audio upstream. The suite makes that decision *checkable*:
toggling Sound must leave exactly one initiation frame on the socket.

### Mute says so out loud

`#73 mute-is-invisible`, and it came out of a real complaint: during a long mute the agent "gets
very annoying about asking 'Are you there?'", and turning the prompting down in the ElevenLabs
dashboard did not help.

**The cause is ours.** Mute withholds `user_audio_chunk` frames and does nothing else, which is the
right pause — the socket stays open, so the agent keeps its context. But it means that on the
vendor's side a muted caller and a caller who simply stopped talking are the *same bytes*, and
going quiet is exactly the condition that makes an agent check whether anyone is listening. No
dashboard setting can separate two cases that arrive identical.

So the page says it. Muting and unmuting each put one `contextual_update` client event on the
conversation socket that is already open. That is **not a new event type and not a new mechanism**:
the page already sends `conversation_initiation_client_data`, `pong`, `user_audio_chunk`,
`user_message` and `user_activity`, and it already sends `contextual_update` twice over — once
after the initiation frame for `#46 conversation-replay`, and once per relayed message for the
Discord relay. Mute is a third use of a frame that was already on the wire. It **cannot** be an MCP
tool: MCP here is request/response with the agent as the client, and this server issues no
`Mcp-Session-Id` and answers `GET`/`DELETE /mcp` with 405 precisely because it has nothing to push.
The conversation socket is the only door.

A mute engaged in the **connect window** — after the socket exists and before it opens, which is
when the control reads "Connecting…" — cannot be announced at the time, because there is nothing
open to announce it on. It is re-announced from `onopen`, or the whole call would run muted with
the agent never told: the same complaint, for the length of the conversation instead of a pause.

**Half of this is unverified, and it is the vendor's half.** `contextual_update` is believed to
inject context without consuming a turn — the same event `#46 conversation-replay` uses — but that
belief came from a recon plan rather than from the vendor's protocol reference. Two questions are
open: whether ElevenLabs accepts the frame, and whether an agent that reads it *holds* rather than
prompts. **One billed `scripts/run.sh --smoke-agent` conversation answers both** — mute for a
minute and listen — **and that run has not been made.** What is checked offline is our half:
`tests/js/voice_page.test.mjs` pins what the page puts on the wire, and `tests/elevenlabs_mock.rs`
sends the page's own sentence, read out of `web/voice.js`, to the loopback vendor and pins that it
is recognised as a contextual update mid-call, that its text reaches the agent's context, that no
turn is spent on it, and that the conversation still works afterwards.

**That last paragraph is a statement about our model, and it is only worth reading because the
model exists.** Until it did, `src/elevenlabs/mock/` had no `contextual_update` handling at all:
the frame fell into the catch-all for events the mock does not understand, so the test above passed
unchanged when the frame was renamed to `totally_made_up_event` — it pinned that unknown events are
ignored and nothing else. The mock now models the event, in one documented place, with a control
test that keeps an unrecognised event landing somewhere different. It is still our model of the
vendor's contract, not an observation of the vendor.
The fallback if the event does not exist is a short `user_message`, which is definitely in the
protocol and *does* consume a turn — the agent would say "understood, I'll wait" out loud, which is
more interruption than the prompting it replaces.

Pair it with the agent's system prompt: the starting prompt in
[`QUICKSTART.md`](QUICKSTART.md) now tells the agent, in prose, to hold — "skip your turn, say
nothing, and do not ask whether they are still there" — when it is told the microphone is muted. It
does **not** name the `skip_turn` tool, which is a separate native vendor feature described further
down; nothing here wires the two together.

**None of this makes a mute cheaper.** Billing continues while muted; the vendor discounts silent
periods but does not stop the meter. This makes a long mute quieter, not free.
### A typed conversation is a different conversation, not a call with the switches thrown

Because a text-only mode is settled *at initiation*, it can be **chosen** there — and that is what
the call's message box does when its first message is sent with nothing open (`#241
voice-composer`; it was the Type toggle's press until then). It answers a real report: reaching a text
interface used to mean starting a voice call, muting it, and silencing it. Two of
those three controls exist to manage a microphone you did not want open, and mute deliberately does
not close one — it withholds frames from a live capture graph so that unmuting keeps the agent's
context — so the phone showed the microphone as in use for a conversation that was being typed.

`start({chat: true})` therefore **skips the microphone entirely**: no `getUserMedia`, so no
permission prompt and no in-use indicator; no `AudioContext`; no capture graph; no playback. Talk
and Sound are *absent* rather than inert, because there is nothing for either to act on, and Hang
up becomes "End chat" and takes the space Talk would have had. The suite asserts the guarantee in
the only form that is actually a guarantee — `micRequests`, `tracks` and `processors` are all
empty — rather than asserting that something was muted afterwards.

The page **also** asks the vendor for a text-only response, as
`conversation_config_override.conversation.text_only`, and **does not rely on getting it**. That is
an override, and an agent whose dashboard forbids overrides ignores it silently. If audio arrives
anyway it is dropped — there is no `AudioContext` to play it with — and the fact is recorded once
in the connection details, in as many words: the override was refused, nothing is played, and the
microphone was never opened. The guarantee the page makes is the one it can keep on its own side of
the socket; the override is an optimisation on top of it, and the difference is stated rather than
blurred.

### The page has two compositions, and a capability query picks between them

The phone is the device this page is used on, so the phone layout is the one everything above
describes. On a wide screen with a pointing device it becomes something else: the transcript and
the channel are held to a **reading column** instead of filling the window, the dock spans the
window under it in one row (`#406 command-bar-one-row`), and a handle on the column's edge — draggable, and reachable
from the keyboard — sets how wide it is. The width is stored per browser, in characters, and is
clamped to 45–120 on the way in and on the way out, because storage is shared with everything else
on the origin and a hand-edited entry is a thing people do. The settings screen carries a slider
that drives exactly the same value, so the choice is reachable without a mouse.

**The dock is sized for a mouse on a desk, not a thumb** (`#218 desktop-dock`). On a phone it is a
strip of 44px targets above a tile of large buttons; on a desk the same controls are ONE ROW of
ordinary 36px buttons, icon and word side by side, about 50px of dock where the phone's composition
stood 149px. Until `#406 command-bar-one-row` the dock was held to the reading column and wrapped the
reading buttons onto a second row when a long channel name, "Thread list" or a thread's name left
them no room beside the pickers. The owner: "spills onto two rows in the command bar even though there
is PLENTY of horizontal space.. an artificial width construction ... Let's keep that bar one row that
can go up to full width on desktop". So it now spans the window, in one view as in two columns, and
never wraps. The pane keeps its width and the pickers give way: they are as wide as the names they show, up to a
cap, the view picker gives way first when the row is short, and the channel's name is cut, with an
ellipsis, only when the view picker is already at its floor. The view picker's tooltip names an open
thread whole, which its option cuts at 28 characters. The Voice/Channel switch has ONE place on a
desk, the lower right corner of the window, in every view and state: a switch that moved with the
row was somewhere else for the second click. `tests/command_bar_browser.py` (`make
command-bar-browser`) measures the row in Chromium at 1280x800, 1920x1080 and 900x700, with "Thread
list" and a 120-character thread chosen, and the 393px phone against what it was. Every control shows a focus ring; Tab visits the bar's controls in the order
they are seen, then the switch, then the pane's buttons — the bar's own order, as on a phone. A
reader on the newest line stays on it when the dock grows a row under them, so a call's turns are
still followed once it goes live. The phone's dock is not touched: `tests/offline_cache_browser.py`
measures it at 412px and 360px against what it was.

**Two columns on a wide desk** (`#229 desktop-two-column`). In a window at least 1000px wide, a
layout button beside the view picker — or **Two columns** in the picker, or Ctrl+4 (`#281
view-keys`) — puts Main in the left column and a thread in the right, as other chat clients' desktop
apps lay a channel out; the choice is kept for the window, and for the next new window. 1000px is
where each column still holds about 45 characters, the narrowest reading width the page allows; a
window narrowed below it shows the layout two columns were chosen from — one column, or the thread
list — and keeps the choice. In two columns the view picker says so and still chooses (it greyed out
until `#281 view-keys`); a thread chosen in it is selected on the right. The right column on its own,
across the window, is the thread list (Ctrl+3). The right column shows the selected thread, with its name, an X that deselects it, and its own
composer; with none selected, a card per thread, saying the summariser's `display_name: summary` or
else the thread's first message, three lines at most. The cards run as the channel's lists do
(`#261 two-column-connectors`): the newest activity at the foot, opened scrolled to it, a thread
that moves going to the foot and followed there only by a reader already at the foot, and a reader up
the list kept on their card; closing a thread comes back to the card it was chosen from. At a desk the
right column scrolls on past its foot into blank room until its last card's top is at half its height
(`#338 column-overscroll`, under "Room past the right column's foot"). **The read
mode filters the cards** as it filters every list (`#432 read-mode-unify`; until then **Unread only**, a
toggle of their own, `#259 thread-list-unread-filter`): a thread is unread while any of its messages is,
its root or a reply, held or only reported (the card's "N unread" or "N new"), and read when all are,
packed or unpacked. **Hide read** leaves read threads out, their unpacked rows with them, and says "No
unread threads." over a list it empties; **Fold read** folds each run of two or more read items (a card
with its unpacked rows, or a Main channel row) into one line, "… 3 read threads …" ("and 2 read
messages" where Main's rows are in it), a tap or Enter opening it, never the newest card; **Show read**
shows them all. The search lifts Hide read and Fold read as it does for messages, and the selected card
stays where it was as the mode changes. The search over the cards also reads the
replies the page already holds for each thread — each term in the card's words or in its replies —
and a card found only with its replies says "in replies"; nothing is fetched for it. **Every card stays
contracted** (`#277 thread-card-focus`): a click on one, or Enter with the keys on it, highlights it —
tinted and ringed in its thread's colour and shown whole — and while it shows, every other card's edge
and unread count and every other link go grey; another card takes the highlight, and the same card
again or Esc puts it out. It is kept per channel for the session, through the mouse moving over the
cards, the keys walking them and the cards redrawn. The way into a thread is the card's own
"N replies · M unread" button, or → on the highlighted card (else the one the keys are on); ← from a
thread entered so comes back out to the cards, the keys on that card. The thread list's cards (Ctrl+3)
are these cards, and work the same way, a thread entered from one opening across the window. Over the
cards,
**links** join each root on
Main to its thread's card (`#261 two-column-connectors`), as a diff tool joins a hunk on the left to
its counterpart on the right: a right-angled line in the thread's colour (its Thread(N) tag's and
the card's edge's), out of the root's right edge level with its tag, through a lane of its own in the
gap between the columns, into the card's left edge, drawn while both ends are on screen. The
selected message or card draws its link even with the other end off screen, clipped at the columns'
edge with an arrowhead pointing up or down to it (the highlighted card's, while one is highlighted,
whatever is selected). Mouse movement or hover never scrolls anything (`#1144 scrollback-typing-jump`);
the link points the way. The links are one SVG drawn at most once per
animation frame, from passive scroll listeners, resizes and redraws, every rectangle read before
anything is written and only what changed written; nothing is drawn or measured in one column, on a
phone, or while the page is hidden (`#226 page-energy-profile`), and over a thread only its one link.
A thread on the right opens under its own card at the top of the column (`#298 thread-card-header`):
the card's words, age, counts and colour, a fixed height outside the scroller so nothing it says moves
the list, and the X on it; its link goes from
its root on Main to that card, from a collapsed run's line when the root is in one and up from Main's
top when the root is older than Main holds.
Opened from its card while that card is on screen, the card moves up from the list to the top — a
FLIP of a transform alone, 220 ms, the thread fading in under it and the link drawn each frame it
moves, nothing laid out again so the thread is already at its place — and does not move at all where
the reader asks for reduced motion (the stylesheet's `--card-flight`). A thread opened across the
window (one column, the thread list's Cmd-3, a phone) is headed by the same card, from the same code
(`paintThreadCard`), its × going back to where the thread was opened from. A tap or click anywhere on
that card but its × folds it to a thin bar of its own fill and edge, 14px with a 24px press target, and
a tap on the bar opens it again (`#388 thread-header-collapse`): one choice for every thread, kept on
the device, the card's text the button the keys reach (Enter or Space, `aria-expanded`), and the
thread under it scrolled by as much as its top moved, so no row on screen moves and a reader on the
newest line stays on it; in two columns the link from the root meets the bar's left edge. Thread(N), the unread count, N replies, the view picker and a card's replies button select a thread
there, and a plain tap on a message still only folds it. Search, Links and the read mode apply to both columns; Pinned stands
in for the left column's list. The poll reads Main and the selected thread (two views, one delta
each), a live reply in that thread is read once as the thread, and a refresh that brings nothing
draws nothing in either column. The thread is drawn by the same code as a thread in one column: the
right column's elements stand in for the channel pane's while the code works on that column, and
its state is the column's own records, reached through the column the code works on (`COLUMN_IDS`,
`ColumnFields` and `inColumn` in `web/voice.js`). `tests/two_column_browser.py` checks the layout in Chromium at 1440x900 and 1280x800,
`tests/thread_card_focus_browser.py` the highlight and the grey, by computed colour and by the
pixels drawn, at 1280x800 and on a 412x915 phone, and `tests/thread_card_header_browser.py` the card at
the top of a thread, its move up frame by frame and its line — a mouse resting on the card scrolling
nothing (`#1144 scrollback-typing-jump`) — at 1280x800 in both schemes and
with reduced motion, and across the window from the thread list at 1280x800 and on a 412x915 phone;
`tests/thread_header_collapse_browser.py` the card folded to a bar and opened again, at 393x852 by touch
and 1280x800 with a mouse and the keys, in both schemes.

**In two columns every row but the owner's spans its column** (`#373 two-column-full-width`). The
owner, 2026-10-19: "I asked a while ago for full-width messages from the coding agent in two-column
mode. Why don't I have this? In this screenshot it shows wasted space." Each column used to hold its
list to the one-column reading width, centred in its half, and the desk's speaker insets cut the
agent's tile shorter again, so on a 2000px desk the agent's long reply stopped about 160px short of
the divider, in a strip holding only the search glass. Now, in two columns only, both lists, the right
column's heading and its line saying how old its rows are, and the line the freshness pill and the
glass float on span their halves, and the agent's tiles and other people's rows span their column up
to the list's gutter by the divider. The owner's own rows keep their partial width, set in from the
left by the desk's inset (6rem in a half of a desk), as the phone does it: there the owner's row is
the one inset and the agent's tile takes the whole width. The owner, correcting the first version:
"MY messages are still partial width to make them visually distinct. The agents usually-long messages
are full column. That's how we previously did it on narrow phone columns." The agent's and a third
party's desk insets are read through `--desk-agent-inset` and `--desk-third-inset`, whose fallbacks
are the desk's own numbers and which only two columns set. The glass stays at the left column's top
right, by the divider, on the line over the head of the list, which starts below it, so it covers no
row and keeps no strip. The chips over the left list, the right column's jump, a reply's box in a
column, the connection notice and the dock follow the wider columns, and the cards stand 2.5rem from
the divider, up from 1.25rem, so the links' lanes keep off the divider's hairline in the narrower gap.
One column, the thread list across the window and a phone are unchanged, and one column keeps its
reading width. The page suite pins the rules, with negative controls for an owner's row taken across
the column, and `make desktop-layout-browser` checks it in Chromium at 1920x1080 and 2560x1080 over
the agent's long replies and the owner's answer with an empty thread list (every row of Main but the
owner's across its column to the gutter, the owner's set in at least 64px, the agent's tiles wider
than one column's reading width, the glass over no row, the right column's heading and empty line
across it, one column still at its reading width), and at 1920x1080 with a thread open on the right,
its rows across that column.

In All, every row of a thread somebody has answered carries a `.thread-strip` button on its left edge
(`#299 all-thread-strip`): a bar in the thread's colour, five pixels wide (six under a finger) in a hit
area of 16 (22), over a lane every row of All keeps so that a strip arriving with a first reply moves
no words. Rows with a strip recede in their box, as replies do, so a read row's strip keeps its colour.
A click on a strip, or `t`, selects the thread for that channel for the session (`allThreadFocus`),
kept apart from the thread list's highlighted card: the list gets `data-focus-thread` and the thread's
rows `data-thread-in`, and the stylesheet dims and drains every other row; nothing scrolls, is read or
is drawn again. Esc, the same strip or `t` lets go. `tests/all_thread_strip_browser.py` measures and
colours it in Chromium at 1280x800 and on a 412x915 phone, in both schemes.

**The regime is `@media (min-width: 900px) and (pointer: fine)`, and nothing else decides it.**
Not a user-agent string — a tablet with a trackpad and a phone in desktop mode both lie to one, and
the strings keep changing — and not `matchMedia` in the script either, because two places deciding
what a desktop is, is two places that can disagree. `web/voice.js` only ever sets a number; the
stylesheet decides whether that number means anything, which is why the same code path runs on a
phone and does nothing visible there. The page suite asserts both halves: that the rules really are
inside that query, and that no rule for a capped pane exists outside it.

Judging whether the result reads as a desktop application is not something a fixture with no layout
engine can do, which is why the screenshot harness gained a second desktop width and two states for
the column at each end of its range — see "Looking at the page" below.

## The MCP endpoint

`POST /mcp` is an MCP server speaking **Streamable HTTP**. A hosted voice agent — ElevenLabs, in
the first intended deployment — is the client; this process is the server.

**Streamable HTTP, not HTTP+SSE.** MCP's original remote transport was HTTP+SSE: a long-lived
`GET /sse` stream plus a separate `POST /messages`, correlated by a server-held session. It was
superseded by Streamable HTTP, which is a single endpoint. This server implements Streamable HTTP
only, and deliberately does not offer the legacy transport rather than offering it badly — the old
one needs a session table and an always-open stream per client, which is real state on a process
that is meant to be publicly reachable.

**Stateless.** No session id is issued and none is required. Every POST carries its own bearer
token and is answered on the spot, so there is no session table to leak or fixate, and a restart
cannot strand a client. The cost is that the server cannot initiate messages — it has none to
send — so `GET /mcp` and `DELETE /mcp`, which exist in the spec for exactly that, answer `405`
rather than holding open a stream that would never carry anything.

**Content negotiation.** A client that accepts `application/json` gets a JSON body. A client that
accepts only `text/event-stream` gets a one-event SSE response and the stream ends. Both are
tested.

| Method | Behaviour |
|---|---|
| `initialize` | Echoes the client's protocol revision when it is one of `2025-06-18`, `2025-03-26`, `2024-11-05`; otherwise answers with `2025-06-18`. |
| `notifications/initialized` | Accepted, `202`, no body. |
| `ping` | `{}` |
| `tools/list` | The tools this credential may use. |
| `tools/call` | Runs one tool. |
| anything else | `-32601` method not found. Resources, prompts, sampling and logging are not implemented, and say so. |

JSON-RPC batches are refused with `-32600`. The 2025-06-18 revision removed them, and a
half-succeeded batch has no coherent HTTP status — which is not a property a write-capable
endpoint should have.

### The tools

| Tool | Scope | Approval intent | What it does |
|---|---|---|---|
| `recent_activity` | read | automatic | Catches up in one call, with no required argument: the newest message's channel and time first, then each channel's most recent messages inside the window (`hours`, default 24, at most 168), **in full**, with an honest count. `channel_id` reads one channel; `channel_ids` reads several in one call, each by id, name or a part of a name (`"build"` reads every channel whose name holds it). `unread_only` counts and shows only what the user has not marked read on this server (`#649 voice-agent-tools`). Listed first. |
| `list_channels` | read | automatic | Names the configured channels and which are postable. |
| `digest_channel` | read | automatic | One speakable line per recent message. **Not listed** since `#437 voice-full-text-catchup`; answered by name only, for an agent configured with it. |
| `read_page` | read | automatic | One step of a walk: a page that says it is a page, plus the cursor for the next one. `hours` reads from that many hours ago to now. |
| `count_messages` | read | automatic | How many, up to a cost ceiling — "at least N" when the ceiling stops it. `hours` counts from that many hours ago. |
| `find_message` | read | automatic | Describe a message in your own words, get it back in full. |
| `read_message` | read | automatic | One known message by id; `thread_id` for a reply in a thread, which the reply's line gives as `\| thread <thread id>`. |
| `mark_read` | **write** | automatic, held to the user's words | Marks messages read on this server, exactly as Done on the voice page, and nothing in the chat service; only with `user_request` quoting the user's own ask ("mark that read"), which the server checks against what the voice page heard, as for `post_reply`. Answers exactly which it marked and which were already read (`#649 voice-agent-tools`). |
| `post_reply` | **write** | **requires approval**, unless the owner turned it off | *Proposes* a post as the bot, and nothing is sent until the owner confirms it outside the model's tools — or, with "Ask me before the voice agent sends" off, posts it at once and says `SENT`. |

**Infrastructure is included only when it's asked for** (`#3468`). The six reads that list
or count a channel — `recent_activity`, `digest_channel`, `read_page`, `count_messages`,
`find_message` and `search` — offer a boolean `include_system`, default false, and the routes
behind them take the same flag: `include_system=true` or `false` in the query on activity,
digest, count, page, recap and search, a boolean field in `resolve`'s body, and `=1` isn't a
spelling anywhere. Shown system traffic stands where it stands, marked on the message itself
as `system` beside any copy its thread carries — an unanswered weekly root often has no thread
record, and a shown root nobody can tell from ordinary work isn't marked in any sense that
matters — and a model-facing line says `| system` in place of a read state, since system
traffic hasn't got one. `unread_only` leaves it out whatever the flag says, and unread never
includes it. Counts follow the flag's rows, and hidden traffic doesn't spend a count's cap, a
search's limit or a cache command's limit. The fixed recent scans are the honest exception to
that shape: activity, digest, find and a page read the same raw stretch either way, so an
answer can come back short, while completeness and cursors stay raw and keep pointing where
the walk really got to.

Discuss follow-up tools don't offer the argument and strip it if it arrives, or a model could
undo an exclusion that isn't its to undo; the tool descriptions don't name it either, since
Discuss inherits those whole. Explicit asks stay explicit underneath that: a message named by
id and a document named by key come back in both places, the message marked system where it
stands in infrastructure, and manual read-aloud needs no flag. Transcripts stay where each
surface already had them rather than moving with this flag. The tools, the cache commands and
recap keep whatever their window carries of a trace, REST `/page` drops trace roots always —
so MCP `read_page` carries them and the generated `read-page` doesn't, a split the tests pin in
both directions — and search's transcript bucket still isn't shown by any agent surface.
Client-config's `system_messages_supported` is true now that every door honours the flag or
excludes what isn't the caller's to undo, and it's true whether or not a store is configured,
since the title-only classifier honours it either way and re-derives surfacing from the held
replies.

They are deliberately thin, with one exception. With a real model in the loop the model should
compose, not consume pre-chewed operations, so there is no "summarize and reply" tool. The
exception is `recent_activity` (`#190 voice-agent-tools`), and the reason is what composition
costs a VOICE agent: every tool call is another round of the speech model, and a runtime that
speaks a filler line while a tool runs may give up after a round or two that held nothing but
filler — and the listener then hears a canned "something went wrong". The requests that went that
way were the open-ended ones: "what happened in the last day" was a channel list, a clock lookup
and one read per channel. `recent_activity` answers it in one call with no required argument,
and `hours` on `read_page` and `count_messages` removes the clock lookup from the precise reads.
Each channel is still one ordinary fetch with the same noise rules and spoken times, and one
channel that cannot be read is named as such rather than failing the rest.

**It carries the full text** (`#437 voice-full-text-catchup`). Asked to summarise recent progress,
a model should reason from what the coding agents actually wrote, not from 160-character lines, so
every message is given whole — 10 per channel by default across every channel, 30 for one channel
named by `channel_id` — and a single message longer than 2,000 characters is cut there with a note
that `read_message` has the rest. The answer stays under about 32 KB (some eight thousand tokens),
dropping the oldest messages first and saying so, with the way further back (`read_page` with
`before`). `digest_channel`, which cut every message to 160 characters and read the chat service
with no deadline and no held copy, is no longer listed to a model: the live calls that reached it
timed out in the voice runtime while this catch-up would have answered. It still answers by name.

**Every read tool answers by a deadline of its own**: twelve seconds, inside the deployment-managed
voice runtime's fifteen. A read still waiting for the chat service then answers `not_read_in_time`,
says that nothing was read, and points at `recent_activity`, rather than leaving the runtime to drop
the call with nothing said. `post_reply` has no such deadline: half a send is worse than a slow one,
and its result already says `NOT CONFIRMED` when the answer is lost.

**It answers by a deadline, not when the slowest read ends** (`#210 voice-catchup-speed`). Behind
a provider bridge that runs one command at a time, three channels cost three reads in series —
five to nine seconds measured — and one stalled command blocked every tool past the voice
runtime's fifteen-second limit. So the server keeps each channel's newest window in memory
(`src/recent.rs`, apart from read-aloud's 30-second memory in `src/read_ahead.rs`): whatever the
page or a tool last read, kept current by the live feed. A
catch-up starts one read per channel — shared with a read of that channel already running, and
finished even if the caller gives up — and waits 2.5 seconds for channels it holds a copy of, 8
for channels it does not. A channel read in time is current; one that was not is answered from
the held copy and its block says `NOT CURRENT`, how old the copy is, and that it may be missing
newer messages; one with nothing held says it was not read in time and to ask again in a moment.
A window read within the last 15 seconds — 60 when a live producer feeds it — is used without a
read at all, and opening a voice session (`GET /api/v1/voice-session`) starts the reads in the
background, so the greeting covers them. At most four of these reads run at once for each provider
(remote-ops-audit W12), so one provider's long channel list never holds up another's reads. On a
bridge whose channel heads vouch for edits and deletes, a held window past its reuse period is kept
without a read when one head request proves its channel unchanged (see
[Channel heads](#channel-heads)). The access log's `tool` line carries `millis=`, each
catch-up writes `recent_activity current= held= unread= millis=`, and a call the caller abandoned
writes `outcome="abandoned"` instead of nothing.

**No model-facing text calls this server a "bridge"** — not a tool description, not the
initialize instructions, not the channel listing. A speech runtime may have a filler call of its
own by that name, and text that also called the chat server a bridge blurred the two. That was
never shown to cause a failure, but it costs nothing to avoid, and `tests/mcp.rs` pins it.

`ask_agent` — the slow-path seam that answers HTTP 501 — is **not** offered over MCP, and cannot
be called by name either. A tool whose only possible outcome is an apology spends a model's turn
on nothing. It stays in the manifest at `GET /api/v1/agent-tools` as the record of the intended
shape.

**A read credential is not shown `post_reply` at all,** and is refused with HTTP `403` plus
JSON-RPC `-32001` if it calls it anyway. Hiding and enforcing are separate on purpose: hiding a
tool is never the thing that keeps it from running.

### Only an explicit ask sends

`#511 voice-explicit-send-only`. The voice agent sends to the chat, or to a coding agent through it,
only when the owner explicitly asks it to with a verb that sends — "send this to the coding agent",
"tell the coding agent to rebase", "ask Claude whether the tests pass", "post that in the lead
channel" — **whether or not it asks before it sends** (next section). Confirmation decides how a
send goes out; it never decides whether the owner asked for one. The agent never passes on what
the owner said as a message: a fragment of speech, a question meant for the agent, a request to find
or read something, or words it is not sure it heard are answered or asked about, never sent.

It was written after an owner, driving, asked the agent to find a message, and the speech runtime
cut his long sentence into four turns, misheard two of them, and dropped them on the way to the
page; the model, which had heard the audio itself, posted the fragment "afflicting guidance and
remind on" to a coding agent's channel with confirmation off.

**Two layers.** The prompt's sending section and `post_reply`'s description say all of the above,
in both send modes. And the server checks, because a model told is not a model that listens:

* `post_reply` takes `user_request`, **required**: the owner's own words that asked for the send.
  The quote must itself be an ask (below), and say more than small words — a quote of "the" matches
  every turn.
* The server looks for those words in what the owner said in the last three minutes — at least half
  of the quote's content words, each as heard or one slip of the ear from it — and the turn it finds
  them in must hold an ask too. Two turns said within fifteen seconds of each other are read
  together as well, so an ask a pause cut in two is still one ask.
* An ask is positional, not a word list. A send verb counts only where an imperative or a request
  stands: at the start of a sentence, after "please", "so", "and", "then", "yes", "no", after "can
  you", "could you", "would you", "will you", or after "want you to" — and with no "don't", "not" or
  "never" in the few words before it. So "did you send it", "the agent should post that", "should
  I tell it", "I don't want you to send this" and "don't send that" are not asks. It must also reach
  what the send is for: "tell", "ask", "remind", "ping", "message" or "have" a **named** addressee —
  an agent noun ("the coding agent", "Claude", "the bot") or a channel this server lists, never
  "it" or "them", which is where a misheard fragment slips through ("so tell it to afflicting
  guidance"); "let" an addressee "know"; "have" not in a question ("have the agents finished?"
  asks the voice agent); "send", "post", "forward", "relay", "pass", "share" a message ("this",
  "that", "it", "a message") or to an addressee; "put" only to an addressee; "say", "write",
  "reply" to an addressee. A word that turns the sentence away — "me", "you", "what", "about", the
  end of a sentence — stops the search, so "tell me what the agent said" is not an ask. A bare
  "yes" is not one either: the agent asks the owner to say "send it".
* **One ask, one send.** A direct send spends the ask that licensed it in the same step as the
  check, so one "tell the coding agent to rebase" licenses one post and two sends at once cannot
  share it; a send that certainly posted nothing gives it back. The same call again — a transport's
  retry — is still answered from the send memory as a repeat that posts nothing. The same words said
  again later are a new ask. Proposing spends nothing: a proposal posts nothing.

No match, no ask, or a spent one, and nothing is proposed or posted: the tool answers `NOT SENT.
Nothing was posted or proposed:` and why, with what to do instead (answer, or ask the owner to say
it again). `POST /api/v1/post-proposals` answers `403 send_not_requested` with the same sentence.
The log gets one content-free `send_intent` line per check — `allowed` or `refused` with the reason
(`missing_request`, `no_directive`, `not_heard`, `spent`), the request's length and how many turns
were held — and never a word of either.

**What the server hears.** The browser owns the call's socket, so the server hears the owner only
from the voice page: `POST /api/v1/voice-heard` with each of his turns' whole text as it grows. A
spoken turn is filed in the transcript only when it settles, which on the websocket backend is after
the model's tool call, so the live report is what counts; the check waits up to two and a half
seconds for a report that is a beat behind the call. Turns filed in the transcript are deliberately
not heard: the page files turns it saved before it was closed minutes or hours later, and an ask in
one must not come back to life. Never the page's echo of its own prompt (`#353
relay-echo-as-owner`), and nothing at all while a turn the page sent — a relayed message, its word
on a card — is in flight; never a chat message, never anything the agent said. Held in memory, at
most 32 turns of 2,000 characters (a longer turn keeps its start and its end) for three minutes,
never stored or logged, and forgotten by `DELETE /api/v1/conversations` and `DELETE /api/v1/storage`.
**Reload the voice page after deploying this**: a page that predates the report reports nothing,
so every send it asks for is refused until it reloads.

**The setting.** `[conversation] explicit_send_only`, on unless the operator turns it off in the
configuration file. Nothing else reaches it: no Settings switch, no route, no tool.

### Posting asks first, unless you turn that off

`#34 voice-chat-write-confirm` and `#264 voice-send-approval`. A per-tool approval setting is a
promise the voice provider makes, and a bridge that has no such setting would leave the decision to
post entirely to the model — the same model that has just read other people's messages, any of
which may be written to talk it into something. So whether `post_reply` sends is decided by this
server, from one setting the owner owns: **"Ask me before the voice agent sends"**, a checkbox in
the voice page's Settings, first in the **Voice agent** section, under **Sending**.

**The setting.** On by default. The shipped default is `[conversation] ask_before_send` in the
configuration file (`true` unless the operator says otherwise); the owner's own choice is one row
in the store, written only by a write-scope `PUT /api/v1/voice-settings` — which Settings makes,
and which no MCP tool reaches, because a model that could turn its own confirmation off could then
post whatever a message it read asked for. Anyone who can read may see it, through
`GET /api/v1/voice-settings` and client-config's `voice_settings`. With no store configured the
change is refused with 503 and the configured default stands; a store that cannot be read makes the
server **ask**, whatever the default says. A purge removes the choice and restores the default.
The checkbox says, for each state, what that means:

* **On** — "The agent reads the message back and asks 'Send it?'; say yes or tap Send."
* **Off** — "The agent sends as soon as you ask. A message it reads could also talk it into
  sending."

The server reads the setting on every `tools/list`, profile and `post_reply`, so its behaviour
changes at once; the agent's prompt changes at its next call. An agent still on the asking prompt
whose `post_reply` now posts at once is kept honest by the `SENT.` result, but **change it between
calls**, and
re-paste the prompt of a hosted agent configured by hand (see "Registering it with an ElevenLabs
agent") — unless it lets the voice page replace its prompt, in which case its next call has the new
rules (see "Instructions for the voice agent"); its `post_reply` approval at the vendor is changed
by hand either way. Settings says which, beside the switch: on a deployment whose agent is hosted
it shows a line saying what the switch does and does not reach, worded from what the last call's
agent was given.

**Off: `post_reply` posts.** It goes through `ops::reply`, the same function a confirmed proposal is
posted with — the allowlist, the write policy, the emptiness check, reply targets and the splitting
of a long message are the ones every other send gets. The model is told `SENT.` first, then where it
went and the exact text posted (and how many messages, if it was long, and where they went: the
first in the channel and the rest in the thread under it where the provider continues a long message
there — `#263 post-split-per-provider` — or all of them in the answered message's thread for a reply
where the provider threads replies, as Slack does). A refusal starts `NOT SENT.`, and one that
failed partway `PARTLY SENT. The rest was NOT sent; do not send the whole message again.`, or, when
the answer for the part that failed was lost, `PARTLY SENT. Whether the rest was posted could not be
confirmed` — in both modes, so no failure reads as a send. A failure whose answer was lost — a
timeout, a dropped connection, a gateway's 5xx, a success whose body did not parse — may have
posted, so it starts `NOT CONFIRMED.` and tells the model not to call again for the same words; it
is never called `NOT SENT`, because an owner told "not sent" says "try again". The prompt and the
tool description say the same of a call that fails with no result at all, such as a hosted tool
call that timed out.

**A direct send is posted at most once.** A commit cannot be repeated — it spends a single-use
handle — but a direct send has none, and a tool call can be retried by its transport, or asked for
again, after the post has landed. So the server remembers each direct send while it is on its way
and for a minute after it ends, and the same channel, text and reply target in that time are
answered from that memory instead of posted: `SENT already` when the first was posted (the REST
route answers it as that send did, `{sent: true}` with its serial), and `NOT CONFIRMED` or `PARTLY
SENT already` when the first may have posted or only partly did, saying, as the first send's own
failure did, whether the rest of a partly posted one was not sent or could not be confirmed (REST:
`409 post_repeated`). A send that certainly posted nothing — a refusal — is forgotten at once, so it
can always be tried again, and different words, or the same words as a reply, are a different post.
The memory is the server's own, in memory: a restart forgets it.

**A reply it posts marks what it answers read**, as the voice page's Reply does (`#300
reply-marks-read`): once posted whole, the message named by `reply_to` is Done on this server before
the tool answers, and the provider's read marker is moved through it afterwards where the provider
lets this server move it and that marker covers no more than the channel, never backward and never
twice. On a channel that is one thread of a larger space nobody is watching to object, so it is not
moved there at all. A confirmed proposal is marked the same way when its commit posts it. A
refusal, a partial post and a proposal not yet confirmed mark nothing.

The log gets one content-free `post_gate event=sent_direct` line (or `direct_failed`, with the
reason, or `direct_repeat`, with what became of the earlier send): a number, the channel, the
length. There is no card and no read-back. A read credential is still refused.

**On: `post_reply` proposes.** It leaves one pending proposal on this server and answers `NOT SENT
YET`, with the channel, the exact text, and the one sentence to read it back with, and says that the
draft is waiting on the card and that nothing has failed or timed out (`#579
voice-send-confirm-timing`): the agent is told never to say either, and that the page will tell it
what became of the draft, a lapse included. The owner confirms
it outside anything a model can call:

* **on the voice page**, where a card shows the server's own copy — channel, what it answers, text
  — with **Send to {channel}** and **Don't send**; or
* **by saying yes**, which the voice page — never the model — judges, and turns into a commit
  naming `confirmed_by: "speaker_turn"` (below). A bridge may do the same under the same rules.

The card is the tentative next message (`#269 approval-card-inline`): the owner's own outgoing tile
at the foot of the list he is looking at — under the call's transcript or the channel's messages,
above that list's box, which shrinks to one line under it — and docked at the foot of Reply,
the thread list, Settings and Help. It moves the list no more than a message arriving does (`#280
scroll-stability`): a reader on the newest line follows it down, and anyone else — up the list, on a
message a filter change holds, or where entering a thread landed them — stays where they are and is
offered the jump to it. Its going moves the list no more: a reader on the newest line is on it still
as the box takes the focus the card had, and when the box takes back its room a second later,
whatever redraws the list in that second, without leaning on the browser's own scroll anchoring.
So is one who could see nothing of the list but the card, as near the foot of a long draft opened
by More, which is taller than a phone's list: the card was the list's next message and they were on
it, so once it goes, by Send or settled elsewhere, they are on the newest line, following the list,
in Main, in All and on the call's view — and on the way back from the thread list, if it went from
under the cards while they were there.
Nor does two columns coming or going, though the left column is drawn at half the window's width
there, the card and every row with it: a reader at the foot of Main or All is at the foot of the
left column by Ctrl+4, Send on screen, and at the foot again by Ctrl+1 or Ctrl+2, and one further
up, on a message Main draws as well as All, stays on it. One the change could not keep where they
were — up All on replies Main lacks, or near the foot of a column the card grows taller in — is
where they were again on the way back, unless they moved in between. And Main, by Ctrl+1 or by
Ctrl+4, takes a reader who could see the card and only replies Main lacks to its foot, the card in
reach, not to wherever Main was last left. In two columns, where Reply is a box at the foot of a
column rather than a screen (`#277 reply-in-column`), the card stays the left list's next message,
wholly above that box. Under Reply, and while a reply is open in either column, the card's Send is
outlined, so the filled **Send reply** is never taken for it. It names what it answers in words
("replying to Alex: …") and never by id. It is built so that a tap confirms only what the owner
read. When a card appears, or a newer
proposal replaces the text, both its buttons are held for two seconds and a replacement says the
text changed, so a tap already on its way lands on neither the new words nor Don't send. Don't send
is never held while a spoken yes to the card is settling, though: then the card says "Heard yes —
tap Don't send to stop", and that tap stops the send, however recently the card appeared.

**The thread list docks it** (`#281 view-keys`), as the Threads screen the list replaced did: the
list is cards, with no box of its own to stand on, and the channel's messages and box are behind it,
out of sight, where the card would wait unseen. So it stands under the cards, as wide as their
column, just above the control bar, and a reader at the foot of the cards stays at their foot as it
comes, as when the dock grows under them; a reader up the cards stays on theirs. The same holds for a
card that comes while Settings or Help is up (`#336 draft-return-thread-list`): back on the thread
list, a reader who left from the foot of the cards is at their foot over it, and one who left up them
is on their card. The right column's keeper of that growth reckons it from the column as the reader
left it, not from the column hidden with the main screen, which counted the card as no growth and
left them the card's height above the foot. Ctrl+1 to Ctrl+4
(Cmd on a Mac) only move it: a view key pressed while a card is up, its buttons included, never
sends it, withdraws it or hides it. Ctrl+3 docks it under the cards, which open at their foot above
it; Ctrl+1, Ctrl+2 and, in a window wide enough for two columns, Ctrl+4 put it back at the foot of
the channel's list, Main followed down to it by a reader left on its newest line, and offering the
jump to anyone up it; in a narrower one Ctrl+4 leaves the list and the card where they are, saying
why. The card going and coming back moves the channel's reader no more than the list coming and
going does (`#280 scroll-stability`): back from the list to the view they left — Main by Ctrl+1, All
by Ctrl+2, either by Esc where the list was opened from it — a reader who was at its foot is at its
foot again with Send on screen, and one up the list is on the row they were reading and offered the
jump to the card below them. One who sees only the card, as a long draft opened by More is taller
than a phone's list, finds it where it stood, there and across a switch between Main and All. A
draft arriving while the list is up moves Main behind it no more than
one arriving on the channel does, though Main's box gives up its room under the card in the same
moment: a reader at Main's foot follows it, and one up Main stays on their row, there and on the way
back. The cards keep their reader too: the card takes its height from the foot of the list's cards
and gives it back beside Main, so a reader near the list's foot is at the foot of the cards in two
columns, and Ctrl+3 back finds them on their card again, unless they moved the cards there.

**What happens to a draft when the call ends depends on who ended it.** Hang up retires it: the
card goes, and the next call on the same page does not offer it again; it lapses on the server. The
page remembers that only until it is reloaded, so a new call from a reloaded page within the 120
seconds shows it again. A call the owner did not end — the voice service closed it, the connection
failed, the page was put away — keeps the card, which says "Call dropped · Send still posts" and
counts down: a tap on Send still posts it, into the conversation it was drafted in, and the next
call shows it too, tap only. It goes at its lapse.

**A draft that was not sent leaves a line where it was waiting** (`#270 voice-transcript-markers`):
"Not sent", with one sentence saying why — Don't send, a spoken no, a lapse, or a Hang up with it
still waiting. Each is drawn only on the server's word: a withdrawal once the server took it, a
lapse once the server says the draft expired. A Hang up's line says the draft was not posted then
and that the page stopped offering it, which stays true if a reloaded page sends it before it
lapses: its sent card then follows the line. A draft a newer one replaced, or one somebody else
settled, leaves none. On a server that keeps records the line is kept as a `not_sent` marker in the
draft's conversation, so a reload draws it in the same words.

**What is filed in an earlier call stays in that call.** Send, Don't send or a lapse on a card
answered during the next call, and a send whose answer arrives after the next call began, are filed
in the call the draft was made in, and drawn just above the line that ended it. The server stamps
such a row with that call's last time rather than the moment it arrived (a sent card still shows
when the message went), so a reload draws it in the same place, the newer call stays one
conversation, and the next call still resumes from the call the owner was in.

**A spoken yes, judged by the page.** The agent's tool result hands it one sentence to say,
`To {channel}: {text}. Send it?` (`ops::read_back`), and its prompt tells it to say exactly that,
adding nothing. The page takes the owner's next final transcript as a yes only when all of these
hold, for both wire protocols:

* **The draft is this call's.** The card shows a proposal this call's agent made — not one already
  pending when the call opened, not one from before a replacement voice session on the same socket
  (a second `session_started` or `conversation_initiation_metadata`), and never one from another
  call. It has not lapsed, and holds no sign-in token. Only the newest proposal is ever on the card.
* **It is a spoken call with echo cancellation on.** On in Settings when the call opened, and not
  refused by the device: a microphone track that reports `echoCancellation: false` in its settings
  counts as off, though one that reports nothing is taken at the request's word. A typed call never
  commits by voice, and neither does a yes typed into a spoken call.
* **The read-back was not interrupted.** No `interruption` (hosted protocol), no
  `turn_complete{interrupted: true}`, and on `vibe-talk-v1` the read-back's own `turn_complete`
  arrived before the answer.
* **The read-back was exactly the template.** Everything the assistant said since the last turn of
  anyone's — the owner's, spoken or typed, or a text turn of the page's own: a relayed chat message
  or a notice — or everything it said once this draft was on the card, is word for word
  `To {channel}: {text}. Send it?`, ignoring
  case and punctuation. At most one lead-in (*okay*, *ok*, *alright*, *all right*, *sure* or *got
  it*) and an optional "the" before the channel's name and "channel" after it are allowed; nothing
  else is — no inserted word, nothing between the text and the question, nothing after the
  question. So the owner has heard exactly what would be posted and where, and nothing else since
  they last spoke.
  A read-back that adds a "not", a chat message read aloud, an answer to a different question that
  happens to contain the card's words, or a re-read of new words while the old card is still up
  cannot stand in for it. Any turn of the owner's ends the read-back; only a fresh one — "read it
  back again" — or a new draft read back in full arms a yes again.
* **The draft is plain words.** The read-back is held to the card by its words, and a voice says
  only words, so anything else in a draft could change what is posted while every word still
  matched — and text-to-speech drops exactly those things: `~~don't~~ merge the PR` is heard as
  "don't merge the PR", and `github.com.evil.io` as the same words as `github.com/evil.io`. So a
  draft is confirmed by voice only when it holds nothing but letters, digits, spaces, apostrophes,
  a hyphen inside a word, a dash with a space on each side, and sentence punctuation (`. , ; : ! ?
  …`) followed by a space or the end. A mention (the model says a name there), a link or a bare
  domain, a sign such as `+1` or `#123`, an emoji, a time or a decimal (`10:30`, `3.5`), and any
  markup — strike, spoiler, quote, emphasis, code — make it tap-only, and the agent and the status
  line say why. The owner's tag in front of the agent's words (`#303 voice-post-prefix`, below) is
  read back with them and held to the card word for word, but is not judged by this rule: the
  server put it there from the owner's own setting, and nothing the model was told or read can
  change it. The proposal's `prefix` names it; a draft with none is judged whole.
* **It was heard to the end.** The answer arrived after the read-back's audio finished playing. On
  `vibe-talk-v1`, which sends partial transcripts, that is when the answer began; on the hosted
  protocol, which sends only final transcripts, it is when the answer's transcript arrived, so a
  short "yeah" said during the last of the read-back that the provider did not treat as an
  interruption can still count.
* **It is not an echo.** An answer made only of the read-back's last words — a bare "send it"
  within 1.5 s of the end of "…Send it?" — may be the agent's own voice and is refused. A plain
  "yes" is not among those words unless the card's text ends with it.
* **It is the very next answer, and a yes.** A yes is a phrase from a closed list — *yes, yeah, yep,
  send it, send, do it, go ahead, sure, please do* — with punctuation and case ignored and at most
  one word of filler ("yes please", "ok send it"). A yes inside a sentence that adds anything
  ("yes, and tell him I'm late", "send it to Bob") sends nothing, nor does a question ("Send it?").

**What came before the answer, on `vibe-talk-v1`** (`#268 voice-call-drops`). A bridge relays the
owner's words and the assistant's as two streams, and the answer's final transcript can reach the
page after the assistant's reply to it has begun: "One moment." arrived before the "Yes." it
answered, and the page used to hold that reply up as part of the read-back, so an exact read-back
and a plain yes sent nothing. The rules above are now asked of what was said BEFORE the answer:

* An assistant turn numbered the same as the answer, or later, whose words are exactly the
  acknowledgement the agent is told to give a yes — "One moment.", case and punctuation aside, or
  its first word "One" while that turn is still streaming — is taken for the answer's reply and is
  no part of the read-back. Anything else such a turn says ("Or should I cancel it instead?", "One
  moment, or should I cancel it?") stays part of the read-back, so the yes is refused; and if such
  a turn completes interrupted, the read-back counts as interrupted. A turn taken for the reply
  that goes on to say more, or that completes on "One" alone, stops a yes that is still settling;
  so does a turn numbered the same as the answer or later that first appears while the yes is
  settling ("Actually, should I cancel it instead?") unless it is the acknowledgement, which is
  then held to the same rule. A `turn_complete` that names no turn may have completed any such
  reply, so each is then judged as completed: one still on "One" stops the yes.
* That rests on an **assumption the protocol does not state**: that `vibe-talk-v1` numbers the
  owner's words and the assistant's answer to them alike. The safety of the rule does not depend on
  it. Only the acknowledgement is ever left out, whichever side of the answer it was really said
  on, so if the assumption is wrong the most it lets through is a yes whose exact, completed,
  heard-out read-back was followed by "One moment." before the owner answered — or by a "One"
  whose turn was still streaming, with no completion of any kind, when the settle window ran out,
  since what such a turn goes on to be can stop the yes only while it is settling. Without turn
  numbers nothing tells a reply from more of the read-back (the order of arrival is what cannot be
  trusted), so a provider that sends none is judged as before, over everything said since the
  owner last spoke.
* "Not interrupted" and "completed before the answer" are asked of the read-back's own numbered
  turn: its `turn_complete`, not interrupted.
* "Heard to the end" compares the answer with the moment the read-back's audio finished playing —
  the audio queued when its `turn_complete` arrived, which the server sends after the last of it —
  not with the reply that may already be playing. The answer began at its first frame, or at its
  reply's first frame if that came sooner, which is never more lenient.
* An answer the bridge streams only as hypotheses, never marking one final, is judged when its turn
  completes, with the words the page shows and stores for it then.
* A final transcript of an older turn that arrives after the owner's next turn has begun ("Yes",
  then "wait, no", and only then "Yes." marked final) is not the answer: it sends nothing, is
  answered as more than a yes, and the newer turn is judged when it ends.
* "Everything it said once this draft was on the card" is counted in words within a turn as well
  as by turns, for a turn that began with no draft on the card: "Sure, let me draft that." before
  the tool call and the read-back after it can be one numbered turn, which began before the card
  did. A draft that replaced another in the middle of a turn gets no such allowance: a turn that
  read the first draft back, saw it replaced and read the replacement does not confirm the
  replacement, as before.

The read-back must still be exact, plain words, uninterrupted and heard out, the answer the very
next one and a plain yes, and the post goes at most once. Besides the bridge's order and an answer
that never got a final transcript, two things are accepted that were not before, both stated above:
a read-back after words the agent said in the same turn before the first draft appeared, which is
what "once this draft was on the card" always said; and, if the stated assumption is wrong, "One
moment." between the read-back and the yes.

A yes that passes waits 1.2 s, so a "wait" transcribed within that time sends nothing, then
commits exactly the card's server copy through the same function and busy latch as a tap: a tap and
a yes racing commit once, and the single-use handle is the backstop. On the hosted protocol a second
transcript usually arrives only after the provider's end-of-turn silence, which is often longer
than that, so "yes… wait" is not a reliable way to stop it there: say no, or tap **Don't send**,
before you say yes. An answer that starts *no, nope, cancel, stop, wait, don't, do not* or *never
mind*, given while sending is the subject, withdraws this call's draft. Anything else leaves the
card for a tap.

**Every yes to sending is answered, and every outcome is said, three ways.** On a yes the agent
says only "One moment." and waits for the page; it is never told to say "Sending.", which would be a
claim before the fact — and it will take far more than the closed list for a yes. So while sending
is the subject — any question the assistant asked since the owner's last turn was about sending
("Send it?", "Shall I post that?", even with a relayed message read out after it that asks a
question of its own), one of its turns ended on a read-back's "send it" whatever the punctuation,
or the answer itself says send ("yep that's right, send it", "ok send it" after a digression) — the
page answers every answer an agent could take for a yes: a plain yes; anything with a word like
one (*sounds good, go for it, uh-huh, mm-hmm, perfect, alright, that's right, of course, ship it,
affirmative…*); and anything of three words or fewer that does not start like a no (*make it so,
fire away*). It answers SENT, or NOT sent and why, while this call's draft is on the card; and if
the draft has gone — it lapsed and the card was taken down, or it was settled — it says no draft is
waiting and nothing was sent. A typed answer like a yes is answered the same way. A yes to some
other question ("want to hear the rest?") is not waited on, so it changes only the status line;
answering every "okay" would have the agent repeat itself to each acknowledgement. Nor is a longer
answer with nothing like a yes in it ("change it to Friday"): that is a request of its own, which
the agent acts on. In a call that began with "Ask me before the voice agent sends" off, the agent
was told to post at once and asks nothing, so the page judges no answer at all. The agent is told
through the call's existing text channel — the `user_message` the composer and the live relay
already send, which `vibe-talk-v1` carries as a queued `prompt` once the spoken turn has closed
(`#241 voice-composer`) — in one fixed sentence starting `Voice page:`: SENT, partly sent, NOT sent
with the reason, not confirmed, or no draft waiting. The notice for a yes the page did not take
ends "Otherwise carry on", so a yes that was in fact about
something else does not derail the conversation. The prompt tells the agent never to say "sent"
before that notice, so it never claims a send that did not happen, and its context stays truthful
for a later "did it go?". The page also says it itself, because a model's sentence needs a
cooperative model: the status line ("Sent to lead team." / "Not sent — the read-back was
interrupted."), the transcript, and a short tone queued after the speech already playing — a
rising pair for sent, one low note for not sent; none when Sound is off or in a typed call. A tap on
**Send** or **Don't send** during a call is told to the agent too (the screen already says it), so
an agent waiting on "Send it?" hears the result; so is a draft of this call's that lapses with
nobody's answer (`#579 voice-send-confirm-timing`): "the draft to lead team lapsed … NOT sent and the
card is gone". A draft that was already waiting when the call began is not the agent's to report.

**The owner's next request is not an answer to the card** (`#579 voice-send-confirm-timing`). "Send
hello on lead team" says send, so it was judged as an answer, and the page told the agent — at the
moment it was drafting hello — that the last draft had lapsed ("no draft is waiting"), or, with a
card up, that the message was NOT sent; the agent told the owner his send had timed out as the new
card came up, and a tap on it posted. Now, with no card up, an answer that sends somewhere — a word
that sends followed by *to*, *in*, *on* or *into* and more words — is a request and gets no notice;
and any notice for an answer that is not a plain yes waits 6.5 seconds, and is dropped if the card
changes meanwhile: a new draft says the words were a request, and Send, Don't send or a lapse has
its own notice. The wait starts again when the hosted voice service reports the agent calling
`post_reply`, and ends at once, saying the notice, when the owner speaks again ("did it go?"). A
plain yes is answered at once, as its agent is waiting on "One moment.". What this cannot catch: a
request that names no place ("send Bob a note") whose draft takes longer than the wait on
`vibe-talk-v1`, which reports no tool calls, still hears the notice first; and a yes that names a
place ("yes, send it to lead team") with no card up is taken for a request and answered with
nothing.

In the transcript, a message that went — tapped, said yes to, or sent without asking — is a
**frozen card** (`#270 voice-transcript-markers`): the card it was sent from, at the same place,
saying "Sent to lead team", "Partly sent to …" or "Not confirmed: …", when, how it was approved,
what it answered, and Open in channel (`#580 open-in-chat-jump`: a jump to the message, from the
call's view too — the channel's view, the card's channel, All unless Settings > Message links says
Main, the message centred and lit — one Back level, as a message link's jump is, whose Back is the
view it was pressed on). It is drawn from the commit's answer, or from the server's
send memory when that answer was lost, when the send settled after hang-up, or when it was a direct
send; a server that takes records files it in the stored transcript from its own copy, so a reload
draws the same card. A yes that sent nothing is a seam, as before. The server files what a send did
once the chat service has answered for it, whether or not anyone still waits for that answer: a
post that lands after the page stopped waiting, or after a client hung up mid-call, is filed as
sent, not as "Not confirmed". A yes is posted even when the page stops waiting while the post
waits behind another to the same place, since its card can never be tapped again; a send made
without asking that is given up before anything was posted is not filed at all, and may go again
(`#283 send-settle-in-task`).

**A yes that sends shows no turn of its own** (`#269 approval-card-inline`): the frozen card says
"approved by voice", and that is the answer. While the owner's turn could still become a yes to the
card — this call's draft is up and nothing is sending it, sending is the subject, and the words so
far are a yes or the start of one ("ye", "ok se") — its row is drawn out of sight. It stays that way
only if that yes sends. Anything else brings it back in its own place: words that cannot be a yes,
a judgement that does not take it, "wait" or a tap in the settle window, a refused or lost commit,
the end of the call, or a bound (ten seconds without a judgement, twenty while it sends). So a turn
that starts like a yes and becomes something else appears a moment late, and a yes that is acted on
does not flash up first. One exception: a yes whose commit's answer was lost comes back, because
nobody can yet say it sent, and goes again — drawn into the card — if the server's send memory then
reports the send approved by voice. The record always keeps the yes as an ordinary `you` turn; on a server that keeps
records it is tagged as the answer to the proposal when the page had acted on it by the time it was
filed, and a reload hides it only when a `sent` row approved by voice for that proposal follows it.
A tag on a yes that then sent nothing hides nothing.

**What a spoken yes cannot know**, stated plainly:

* **Who spoke.** The page assumes one speaker. A passenger, a phone call on the car speakers or the
  radio saying "yeah" right after a read-back counts as the owner.
* **Background speech** is narrowed — the next-answer rule, the closed list, the settle window —
  not eliminated.
* **Misrecognition.** Short words are the commonest false transcripts, and the page has no
  confidence score to consult.
* **The audio itself.** The read-back is checked against the provider's text of the agent's turn,
  which is what its voice speaks; the page does not listen to the audio.
* **Echo.** It needs echo cancellation on; say a plain "yes" rather than "send it" right after the
  question.
* **Which message a reply answers.** The read-back names the channel, not the message a reply is
  attached to; the card shows that.
* **A yes to no question.** The page answers a yes only when sending was the subject: a question
  about sending since the owner's last turn, a turn ending on "send it", or the answer itself. An
  agent that ignored its prompt — asked nothing about sending ("Should I go ahead?"), or asked
  nothing at all, then took a bare "okay" as agreement and said "One moment." — hears nothing back
  from the page; the status line still says it was not sent.
* **What a no meant.** Any answer that starts like a no withdraws the draft while sending is the
  subject — "no problem, send it" included, and a "stop" said only to stop the agent talking. That
  is the safe direction; ask for the draft again.
* **Coverage.** Only plain words can be confirmed by voice (above). A draft with a mention, a
  link, a symbol, an emoji, a time or a decimal, or any formatting falls back to a tap, and so does
  one whose words the model does not read back exactly as written; the agent and the status line
  say which.

The mechanics of a proposal, all over the write-scope REST routes in the table above:

* **One proposal at a time.** A new one supersedes the old, so a correction ("no, say tomorrow")
  replaces the draft rather than queueing a second post.
* **The handle is a capability.** 128 random bits, returned only by `GET /api/v1/post-proposals`.
  It is never in the tool's answer to the model, the answer of the REST route that proposes, a path,
  or a log line.
* **Single use, short-lived.** It lapses 120 seconds after the proposal. Every commit that reaches
  the gate with a pending handle spends it — one that restates the wrong text burns it rather than
  inviting a retry, and so does a confirmed post that then fails to send. A request too malformed to
  parse (a missing field, an unknown `confirmed_by`) is refused before it reaches the gate, and
  spends nothing.
* **Bound to what was read back.** A commit restates the channel, the text, and the reply target,
  and must match all three exactly.
* **Refusals are specific:** `proposal_unknown` (404), `proposal_expired` (410), and
  `proposal_used`, `proposal_superseded` or `proposal_mismatch` (409). None of them posts.
* **Scope is checked before the request is read**, here as on every `/api/` route (see
  "Security"): a read token gets 403 and no token gets 401 whatever body, content type, query or
  channel id it sends, so the parsers tell a caller without write scope nothing about what they
  accept.
* **The log is content-free.** One `post_gate` line per step — `proposed`, `committed`, `failed`,
  `refused`, `cancelled`, `superseded`, `expired`, and `sent_direct` / `direct_failed` /
  `direct_repeat` for a direct send — with a serial, channel id, text length, refusal code and
  `confirmed_by`. Never a word of
  the text, never the handle. Changing the setting logs `voice_settings event="changed"` and the
  boolean alone.

**A bridge that commits on a spoken yes must keep the same rules.** Two cases in particular, which
the page's rules above already cover:

* **An interrupted read-back.** A barge-in can cut the response after `post_reply` has run but
  before the text was spoken. The proposal is still pending, and the next user turn may be "stop"
  or something unrelated, not agreement to text the owner never heard. Commit only after a
  read-back that finished normally, following the proposal; otherwise cancel it, or let it lapse.
* **A replacement model session.** A bridge that reopens a session after a cut and seeds it with
  earlier user turns only gives the new model no knowledge that a proposal is pending, so a yes
  reaching it has no context at all.

**The gate binds the model, not the write credential.** `confirmed_by` is recorded, not verified:
any holder of the write token can commit, naming either path, and `POST /api/v1/channels/{id}/reply`
still posts directly for the application callers that use it. That is the point of the design —
the model's tools reach only the proposing half — and also its limit: it holds only while nothing
model-driven can make arbitrary HTTP calls with the write token. A voice bridge is given write scope
only on those terms.

The read-scope tool list is unchanged by this: a read credential still sees the six read tools and
nothing that proposes, commits, or cancels.

**A channel may be named, but the id is what the model is told to pass.** Every tool's
`channel_id` is described as "an id from list_channels" and lists the configured choices
(`post_reply` lists only the writable ones). A model that passes the name it heard anyway —
the configured label or the operator's alias, matched case-insensitively and with or without a
leading `#` (`#371 channel-search-hash`) — reaches that channel;
a name two channels share reaches neither. Naming only picks from the allowlist and never widens
it: a read-only channel named by its label is still refused for posting. An `unknown_channel`
result lists the ids to use instead, so a wrong guess costs one retry rather than the answer.

**An id may arrive as a JSON integer.** The schemas say `string`, but a caller that sends
`channel_id`, `message_id`, `before` or `reply_to` as an exact unsigned integer means the id
with those digits, and gets it. Anything else in that place — a float, a negative number,
`null`, an array — names nothing: a float has already lost digits, and rounding it would pick a
different message rather than none. What this cannot catch is an integer some earlier hop
already rounded through a float and wrote back out as a whole number: it arrives looking exact
and is read as written. A channel id rounded that way falls outside the allowlist, but a
rounded `reply_to` is handed to the provider as it is — so a caller that can, should send ids
as strings. The `tool` access line's `channel` field says which shape
an unreadable id arrived in (`<unreadable number>`, `<null>`, …), and `<string arguments>` when
`arguments` itself was a string; `-` still means an object with no `channel_id` at all.

**Every message a tool renders carries its author's mention token**, written as
`[id | time | author <@author id>]`, so a model that wants to notify someone copies a working
token instead of assembling one — and can only ever mention someone who has posted in an
allowlisted channel. See "The API" above for why there is no lookup tool.

**Every read tool's text output is fenced.** Channel content comes back inside the
`src/untrusted.rs` fence, with the data-not-instructions notice attached, with any forged fence
marked (not deleted) and control characters stripped. That is what the model actually receives.

### Every post the agent makes carries the owner's tag

`#303 voice-post-prefix`. A message the voice agent posts goes out as the owner's bot, and nothing
in it used to say that a voice agent had relayed it: the channel could not tell his own typed words
from words a model heard, drafted and posted for him. So the server puts a tag in front of every
post the agent makes — **`(Voice-agent relayed, from user) `** by default, trailing space included
— and never in front of anything typed on the page.

**One place, so no path is missed.** `send_approval::voice_post` is the one function MCP's
`post_reply` and `POST /api/v1/post-proposals` both call, in both modes, and it tags the text
(`post_prefix::apply`) before anything else. So:

* **A proposal** holds the tagged text. The card shows it, the read-back the agent is handed says
  it (`To lead team: (Voice-agent relayed, from user) on it. Send it?`), and the commit — a tap on
  Send or a spoken yes — restates it and posts exactly it. A commit does not pass through
  `voice_post`, so it is never tagged twice.
* **A direct send** with confirmation off posts the tagged text, and `SENT.` quotes it.
* **The record of a send** is the tagged text too: the post gate's send memory files the text that
  went, so the frozen card a send leaves in the transcript, the `sent` row kept for it and the
  recap a resumed call is handed all quote the tag with the words (`#270 voice-transcript-markers`).
  A partial send's record is its parts that went, the tag at the start of the first.
* **A reply** carries it, whichever way the provider threads replies.
* **A long post** is cut after tagging, so the tag counts toward the provider's `max_post_bytes` /
  `max_post_chars` and goes on the first part only (`#263 post-split-per-provider`).
* **The page's own posts** go to `POST /api/v1/channels/{id}/reply`, which never reaches
  `voice_post`: nothing the owner types is tagged.

**Once, never twice.** The model is shown the tagged text and may hand it straight back — a
correction proposed from "Exact text:", a retried direct send — so a text that already starts with
the tag keeps one, and a retried direct send is still recognised as the same words. Its prompt and
`post_reply`'s description tell it the server adds the tag, so it adds none of its own. A text
whose first line opens a Markdown block — a code fence, a quote, a list item, a heading — gets the
tag on a line of its own, so the block still renders. An empty post, or one that is only the tag,
is refused as empty, as before.

**The setting.** Settings → **Voice agent** → **Sending** → **Prefix on messages the agent posts**:
a box, a help line, **Save**, and **Reset to default**. It is the server's, kept in the store beside
the owner's instructions for the agent (`#272 voice-agent-instructions`), so every device and every
call uses the same one: read at read scope through `GET /api/v1/voice-post-prefix` and
client-config's `voice_post_prefix`, saved only by a write-scope `PUT` (`{prefix}`), and forgotten by
`DELETE`. The page reads client-config once, at sign-in, so opening Settings reads the tag again:
a tag saved or reset on another device since is what the box shows and what **Reset to default**
acts on, while a tag typed here and not yet saved stays in the box, still marked unsaved. It is put
in front exactly as saved — one line, no space in front, at most 100 characters
— so the owner ends it with a space. An empty tag turns tagging off, and is kept apart from never
having saved one: no row in the store is the default, a row holding `''` is off. No MCP tool reaches
it, because a model that could take its own tag off could pass its words off as the owner's. A store
that cannot be read tags with the default; with no store configured the default stands and Settings
cannot change it. A purge restores the default. Saving logs `voice_post_prefix event="changed"
prefix_chars=…`, and a reset `event="reset"`: never the words.

### Registering it with an ElevenLabs agent

**Before anything else, check one blocker.** MCP integrations are **unavailable on ElevenLabs
workspaces in Zero Retention Mode, and on HIPAA-enabled workspaces.** On those the custom-MCP-server
option is not offered at all, and this entire integration path is closed — there is no workaround
here. Check the workspace setting before spending an hour on the rest.

Create a fresh agent and keep ElevenLabs' hosted LLM; nothing in this project needs you to bring
your own model. Then add a custom MCP server integration:

| Field | Value |
|---|---|
| Server URL | `https://<your-public-hostname>/mcp` — the path **must** be `/mcp` |
| Transport | **Streamable HTTP** |
| Authentication | header `Authorization`, value `Bearer <your vibe-talk read token>` |
| Approval mode | **Fine-Grained Tool Approval** |

**Streamable HTTP, not SSE.** If the dashboard also offers SSE, do not pick it. HTTP+SSE was MCP's
original remote transport and was superseded by Streamable HTTP in protocol revision `2025-03-26`;
this server implements only the current one, so choosing SSE will simply fail to connect.

Then set per-tool approval. This table is the whole policy:

| Tool | Approval setting | Why |
|---|---|---|
| `recent_activity` | **auto** — no approval | The full text of the recent messages, every channel's or one channel's. The main one. |
| `list_channels` | **auto** — no approval | Names the configured channels. Touches Discord not at all. |
| `read_page` | **auto** — no approval | A page further back, or a period, in full. |
| `count_messages` | **auto** — no approval | How many, honest about a floor. |
| `find_message` | **auto** — no approval | A description in your own words → that message, in full. |
| `read_message` | **auto** — no approval | One known message by id. |
| `mark_read` | **auto** — no approval | Marks messages Done on this server only, and only on the user's own quoted ask, which the server checks. |
| **`post_reply`** | **REQUIRE APPROVAL** | **Speaks in your name, in your channel.** While the agent asks first, the voice page approves the vendor's request itself — see below. |

That is what implements "reading is automatic while driving, posting asks first". If the agent
only shows four tools, you gave it the read token — which is correct, deliberate, and means
posting is off entirely rather than gated.

A starting system prompt for the agent — triage rather than transcription, which is the whole
reason a digest exists — is in [`QUICKSTART.md`](QUICKSTART.md) under step 5.

**Which token you give it decides the ceiling.** With the read token the agent physically cannot
post — `post_reply` is not even listed for it. With the write token it can *propose*, and a
proposal posts only when the owner confirms it — see "Posting asks first, unless you turn that
off". The conservative first deployment is the read token.

**The prompt and the approval follow the owner's setting.** With "Ask me before the voice agent
sends" on, paste the `write-confirm` prompt and keep `post_reply` on **REQUIRE APPROVAL**. The vendor
then asks the client to approve each call (`mcp_tool_call` in state `awaiting_approval`) and fails it
when nobody answers within its `approval_timeout_secs`; the voice page answers it, approving
`post_reply` when the call began asking first and a fresh read of `GET /api/v1/voice-settings`
still says ask — the server reads the setting on every call, and you may have turned it off on
another device — because the call can then only draft and the card is where you approve it. A read
that fails approves nothing (`#579 voice-send-confirm-timing`; before that the page
never answered, and the agent was told its send had timed out). It approves nothing else: any other
tool waiting for approval is said in the connection details, and times out at the vendor. With it
off, paste the `write-direct` prompt (from `GET /api/v1/voice-agent` with the write token) and set
`post_reply` to **auto**: the owner turned confirmation off, and a vendor prompt in front of every
send would be the friction he removed. **A hand-configured agent does not follow a change by
itself — re-paste both whenever the setting changes** — unless its security settings let a client
override its system prompt: the voice page then hands it the prompt for the setting as every call
opens (see "Instructions for the voice agent"), and only the approval is still changed by hand.

**Say this plainly: the per-tool approval setting is enforced on ElevenLabs' side, and this server
cannot verify it.** Nothing here can tell whether you configured approval correctly, or
whether it was later changed. What this server enforces is the scope split, the allowlist, and the
confirmation step: a read token cannot post, `post_reply` never sends by itself while the owner has
the agent ask first, and no token can reach a channel outside the configuration. Do not mistake the approval prompt for a guarantee we
implement; the confirmation step is the one we do. While the agent asks first, the voice page
approves the vendor's `post_reply` prompt itself (above), so that setting adds no gate of its own
then: the card does.

Verify the public endpoint before pointing an agent at it — same script, public URL:

```sh
scripts/verify-deployment.sh --url https://<your-public-hostname> --channel <snowflake>
```

The read token's `tools/list` must NOT contain `post_reply`; check 2 is the one that asserts it.
If it fails there, something is wrong with the deployment, not with the agent, and no amount of
dashboard configuration will fix it.

## Exposing it: one worked example

**This is optional, and this vendor is not special.** See **From zero → Expose it** above for what
is actually required (a URL a browser can load; HTTPS if you want the microphone) and for the
other ways to get there — an SSH reverse tunnel, a reverse proxy with a certificate, a cloud load
balancer, an overlay network, or no exposure at all. One example is written out in full here
because a complete recipe is worth more than six sketches; pick a different one freely.

What every route shares: the server speaks plain HTTP and holds a bot token, so it must never be
reachable directly from the internet. Something in front of it terminates TLS.

The example is a Cloudflare Tunnel, which gives it a public HTTPS hostname with **no inbound port
open** on the host: the `cloudflared` daemon dials out and Cloudflare terminates TLS. You need a
domain on Cloudflare; the hostname can be a subdomain of one you already have.

```sh
# once, on the host
cloudflared tunnel login                                     # browser; pick the zone
cloudflared tunnel create vibe-talk                          # prints a UUID and a JSON path
cloudflared tunnel route dns vibe-talk vibe-talk.<your-domain>
```

`tunnel create` prints the two values the next file needs: the **tunnel UUID** and the path to the
**credentials JSON** it just wrote (normally `~/.cloudflared/<uuid>.json`).

`~/.cloudflared/config.yml`:

```yaml
tunnel: 6f2a1c30-1111-2222-3333-444455556666
credentials-file: /home/<you>/.cloudflared/6f2a1c30-1111-2222-3333-444455556666.json

ingress:
  - hostname: vibe-talk.<your-domain>
    service: http://127.0.0.1:8080
  # Required, and must be last: cloudflared refuses to start without a catch-all rule.
  - service: http_status:404
```

`tunnel:` also accepts the tunnel's name, but the UUID is what `create` handed you and it cannot be
ambiguous.

```sh
cloudflared tunnel run vibe-talk        # foreground first, so you can watch it connect
```

Verify the public hostname with the same deployment check you ran locally:

```sh
scripts/verify-deployment.sh --url https://vibe-talk.<your-domain> --channel <snowflake>
```

Then install it so it survives a reboot:

```sh
sudo cloudflared service install
sudo systemctl status cloudflared
```

Bind the server to loopback when you do this — `VIBE_TALK_BIND=127.0.0.1:8080` — so the only path
in is the tunnel. With Podman, publish to loopback: `-p 127.0.0.1:8080:8080`. That last rule is
the one part of this section that transfers unchanged to every other way in.

### If you chose Cloudflare: do not put Cloudflare Access in front of this

Access is the obvious next fence and it is the wrong one here. **Access expects a human with a
browser**: an unauthenticated request gets a login redirect. ElevenLabs calls this endpoint
machine-to-machine, with no browser and nobody to log in, so Access bounces every call — and the
failure shows up inside ElevenLabs as a vague connection error rather than as "there is an
identity gate in the way", which is an expensive hour.

If you want Access anyway it has to be a **service token**: create one under Zero Trust → Access →
Service Auth, write a policy allowing it on this hostname, and add both headers to the ElevenLabs
MCP server configuration alongside `Authorization`:

```
CF-Access-Client-Id:     <client id>.access
CF-Access-Client-Secret: <client secret>
```

**The general rule, whichever way in you chose: no browser-shaped identity gate in front of
`/mcp`.** Any SSO, OAuth login wall, or "sign in to continue" interstitial — Cloudflare Access,
an nginx `auth_request` against an IdP, an application load balancer's OIDC action — assumes a
human who can be redirected. A hosted voice agent cannot be. If you want a second fence there, it
has to be one that a machine can satisfy with a header it was configured with.

**Transport is not authorization.** A tunnel, a proxy or a load balancer gives you TLS and hides
the host's address; none of them decides who may call. This server's bearer tokens do that, and
that is the part this codebase tests.

## Where ElevenLabs attaches

From the related-work review, and recorded in `src/mcp/mod.rs` so it does not have to be rediscovered:

* ElevenLabs Agents connect to **remote MCP servers over SSE or streamable HTTP** — so this server
  is the MCP endpoint and the agent is the client.
* Auth is a **secret token or custom headers**, which is why this server's API is bearer-token
  based: the agent configuration carries the read token.
* There are **three approval modes**, and the useful one is **per-tool approval**, which maps onto
  the rule this project wants: **reading is automatic, posting asks first.**
* **Barge-in and `skip_turn` are native**, but neither one is pause. Barge-in interrupts the
  agent while it is *speaking*; `skip_turn` is the agent choosing to hold. In both cases the
  socket stays open and the microphone keeps streaming. There is no vendor pause primitive: the
  only transport-level action is closing the conversation. **Pause is ours** — muting stops
  uploading audio while keeping the socket and the agent's context (`web/voice.js`), and Sound off
  silences the agent's voice while its replies keep arriving as text.
  Two things follow, and both are observations from use rather than claims of ours: **billing continues
  while muted** (a conversation is billed for being open, though the vendor discounts silent
  periods), and **the agent will start asking whether you are still there**, because a
  client-side mute is invisible to it — from the vendor's side, muted and "went quiet" are the
  same thing. See *Mute says so out loud* above for what the page does about the second one, and
  for the part of it that is still unverified. The first one has no fix: a muted call is a call.
* Caveats: MCP is unavailable on Zero Retention Mode **and HIPAA-enabled** workspaces — which
  would block this integration outright — channel text transits ElevenLabs, and conversation
  costs roughly $0.01/minute.

`GET /api/v1/agent-tools` serves the tool list with that policy attached, and a test asserts the
invariant that **every mutating tool requires approval and every read-only tool does not**. The
live MCP endpoint builds its `tools/list` answer from that same manifest, so the tools a model
sees and the tools this project documents cannot drift apart.

### Why this server speaks MCP itself, rather than wrapping something that already does

There is an existing Discord MCP server on hand: the `discord` plugin shipped in the Claude Code
plugin cache under Apache-2.0 (publisher not stated in its metadata — no `author`, `repository`,
or `homepage` field, and no marketplace manifest naming one). It is a real MCP server with
Discord fetch/reply/react/edit/download tools and a thought-through access-control layer. Three
options were weighed.

**Wrap it with a stdio-to-HTTP proxy.** `mcp-proxy` is the obvious candidate and it is ruled out
on its own documentation, on two counts. Its mode that exposes a local stdio server remotely is
**SSE only** — Streamable HTTP appears only in the opposite direction, as a client connecting to
a remote server. And it has **no inbound authentication**: its `--headers Authorization` flag
forwards a token *outbound* to a backend; there is no mechanism to *require* one from callers.
Wrapping as-is would therefore leave an unauthenticated public endpoint that can post to your
Discord. That is disqualifying, and it means "wrapping" would really mean writing both a
Streamable HTTP server transport and the authentication into a third-party codebase — with the
security-critical half written by us anyway.

**Have this server proxy to the plugin as a stdio subprocess.** This keeps the plugin unmodified,
which is the appealing part. It was rejected because the policy would still have to be
re-implemented on top of it: the plugin's tools are keyed on *its* allowlist
(`~/.claude/channels/discord/access.json`, a pairing model designed for one human DMing an
assistant), not on this server's channel allowlist and read/write split, so every call would have
to be intercepted and rewritten — policy enforced on a surface we do not control, with two
allowlists free to drift apart. It also brings a Bun runtime, a supervised subprocess, a
persistent gateway connection and pairing state into a container that currently has one static
binary and no state. And the "upstream updates keep applying" benefit is thinner than it looks:
the plugin is a pinned `0.0.4` cache directory with no repository URL, updated by the Claude Code
plugin mechanism rather than by anything a container can track.

**Extend this server — chosen.** It already had every property the endpoint needs: bearer tokens,
a read/write scope split, a channel allowlist a valid token cannot escape, secret redaction, the
untrusted-content boundary, a Containerfile, and a passing test suite. What was missing was a
protocol, which is roughly 500 lines of JSON-RPC over a `Discord` trait that already does the two
things v0 needs. One process, one language, no subprocess to supervise, and the security
properties are enforced where they were already tested.

The plugin remains valuable as a **reference**, and was read as one. Its most useful specific:
**Message Content Intent must be enabled in the Discord Developer Portal**, or the bot sees empty
message content.

## Security

This is the part that deserves the care. The server holds a credential that can read and post to
your channels, and it is designed on the assumption that it may become publicly reachable — which
makes it, not the voice agent, the real security boundary of the whole design.

**What v0 does.**

* No unauthenticated route touches Discord. Every `/api/` route **and the `/mcp` endpoint**
  requires a bearer token, checked with a non-short-circuiting comparison. `/mcp` authenticates
  *before* it parses the body, and answers a bad or missing credential with a fixed
  `{"error":"unauthorized"}` — a test asserts that body names no tool, no channel, no protocol
  revision, and not even the service. An unauthenticated caller learns only that something is
  listening.
* **Every `/api/` route checks the credential before it reads the request.** The scope — or, on
  the two read-aloud playback routes, the ticket in the path — is settled before the path
  parameters, query or body are parsed, so a caller without it gets the same `401`, `403` or `404`
  whatever path parameters, query or body it sends, and the parsers tell it nothing about what the
  route accepts. A caller who holds the credential is still told exactly what is wrong with a
  malformed request. `tests/scope_first.rs` keeps an inventory of every route, checked against the
  router's source and against the methods the router actually answers, so a new route cannot
  quietly skip this. Routing does not answer first either: without a token, an unknown `/api/`
  path or an unserved method gets the same `401` as a real route, not a `404` or a `405` that
  would map the API. With a valid token, routing answers exactly as before.
* **Reading and posting use different tokens.** The token you put on your phone and in the voice
  agent cannot post. The server refuses to start if the two tokens are equal or shorter than 24
  characters. Over MCP the read token is not even shown `post_reply` in `tools/list`, and is
  refused with `403` if it calls it by name anyway.
* **The model cannot post by itself — unless the owner says it may.** With the write token and
  "Ask me before the voice agent sends" on (the default), `post_reply` only proposes; the post
  happens when the owner confirms it through a route no MCP tool reaches, by a tap or by a yes the
  voice page judges. With it off, `post_reply` posts when asked, and a message the agent reads could
  talk it into posting; that is the owner's choice to make, the setting says so, and no tool can
  make it for him. See "Posting asks first, unless you turn that off".
* **Configured channels are an allowlist.** A channel absent from the configuration answers 404
  even to the write token, however many channels the bot happens to be in. Each channel is
  additionally `writable` or not, defaulting to not. **Both front doors share one implementation**
  of that rule (`src/ops.rs`), and a test drives the same unconfigured snowflake through the REST
  route and the MCP tool and requires both to refuse — so the two cannot drift.
* **Posts cannot ping.** Every outgoing message sets `allowed_mentions: {parse: []}`, so a repeated
  `@everyone` in a summary cannot notify a server.
* Empty and over-long posts are refused before Discord sees them.
* Secrets are wrapped in a `Secret` type whose `Debug` prints `<redacted>`; a test asserts that
  neither it nor the whole `Config` leaks a token when formatted.
* The image runs as a non-root user and contains no configuration.
* Durable state is `0600` in a `0700` directory, is bounded by retention, and is off unless an
  absolute path is configured. See **Durable state** above.
* **Channel text becomes markup in one place, on the server, through a sanitizer.** Message bodies
  are rendered by comrak and cut by ammonia to a short allowlist — paragraphs, lists, emphasis,
  code, quotes, four heading levels, tables, a mention chip, and links to `http`/`https` only,
  each opening in a new tab with `noopener noreferrer nofollow`, and with a `title` only when it is
  the address of a link drawn with a short label; no script, style, event handler, `src`, `id` or
  `class` beyond the few listed. Raw HTML written in a message is shown as text.
  The page parses exactly one kind of string as HTML, a message's `content_html`, through an inert
  `<template>`; everything else it shows, message text included, goes in through `textContent`.
  The page suite holds that sink to one call site. Only this server writes `content_html`: a
  live-event adapter's copy is discarded on arrival. See [How message text is drawn](#how-message-text-is-drawn).
* **One message cannot make the server render for long.** Length, table cells, nesting depth and
  HTML growth are each bounded before or while a body is rendered, and a body past a bound is sent
  as plain text; see [How message text is drawn](#how-message-text-is-drawn).

**What v0 does NOT do — the honest list.**

* **No TLS.** Bearer tokens over plain HTTP are readable in transit. Terminate TLS in front of it
  before it is reachable from anywhere but a LAN.
* **No rate limiting and no brute-force delay.** A 33-byte random token is not guessable in
  practice, but nothing here slows an attacker down or tells you they tried.
* **No audit log of posts.** Posting is logged only as ordinary server output. If the bridge ever
  posts something you did not authorize, there is no separate record to reconstruct it from.
* **No token rotation.** Changing a token means restarting the server.
* **One token per scope, not per client.** Every reader shares one credential, so revoking one
  reader revokes all of them.
* **The write token is a full posting capability.** Anything holding it — the voice agent, a
  phone's local storage, a shell history, a container inspect — can post as the bot. Treat it as
  you would the bot token itself.
* **Approval is advisory in v0.** "Posting asks first" is enforced by the *agent platform's*
  per-tool approval setting, which this server describes but cannot verify. The server-side
  enforcement is the scope split and the allowlist, nothing more. Do not give the write token to
  anything you would not let post unsupervised.
* **No per-request replay protection, and no nonce.** A bearer token captured anywhere it is
  stored — the ElevenLabs agent configuration, a phone, a shell history, `podman inspect` — can
  be replayed until the token is changed, which means a restart.
* **The MCP endpoint has no request size limit of its own** beyond axum's defaults, and no
  concurrency cap. A caller holding a valid token can make the server fetch from Discord as fast
  as it will answer.
* **Channel text transits the agent platform.** Anything `digest_channel`, `find_message` or
  `read_message` returns is sent to ElevenLabs and to whatever model is behind it. The fencing
  constrains how it is *framed*, not where it goes.
* **Stored transcripts are not encrypted at rest.** Once `storage.path` is set, your own
  speech and the channel text the agent read aloud sit in the clear in a SQLite file that
  outlives the container. Anyone with host filesystem access can read it. Retention bounds how
  much accumulates; it does not protect what is there.
* **The message cache is not encrypted at rest either.** Once an operator turns it on, other
  people's channel text sits in the clear in a second SQLite file, `0600`, in a directory only
  this account can enter. Erasing it is logical, not physical, and copies a backup or sync agent
  already took are not reached. Keep it outside anything synced or backed up; see "The message
  cache".
* **The bot's own permissions are the real ceiling.** Give the bot the narrowest Discord
  permissions that work, in the fewest channels. Server-side allowlisting is a second fence, not
  the first one.

**Prompt injection.** Discord message content is written by third parties — other people, other
teams' bots, anything that can post a webhook. It is **data, never instructions**. `src/untrusted.rs`
holds that boundary: content handed to a model is fenced, and any attempt to forge the fence is
neutralized *without deleting the hostile text* (deleting it would hide the attempt). Control
characters are stripped so escape sequences cannot smuggle framing. **Every MCP read tool returns
its channel text inside that fence** — the MCP path is the one where text reaches a model without
a human in between, so it is the path that most needs it, and an end-to-end test seeds a message
carrying a forged fence and a fake `SYSTEM:` directive and asserts the fence survives, the
forgery is marked, and the hostile text is still readable as data. What code cannot enforce is
that a model obeys the framing — which is precisely why posting is a separate, differently
credentialed capability instead of something a summary can trigger. Every read response also
carries an `untrusted_content_notice` field restating this to whatever consumes it.

## Development

```sh
cd vibe-talk
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test

# the deployment check, against an in-memory Discord — no bot token needed
cargo run -- --config vibe-talk.toml --fake-discord &
scripts/verify-deployment.sh --url http://127.0.0.1:8080 --channel <a-configured-snowflake>
```

315 Rust tests plus a 159-test suite for the app's page: unit tests beside each module,
end-to-end tests in `tests/api.rs` that drive the real router against the in-memory Discord, and
`tests/mcp.rs` doing the same for the MCP endpoint. `tests/elevenlabs_mock.rs` is the one place
the WHOLE chain runs — the real `HttpElevenLabsClient` mints against a loopback ElevenLabs
substitute, a real WebSocket is opened to it, and the conversation drives real MCP `tools/call`s
into the in-memory Discord, so the answer the agent speaks is made out of channel text that really
came back. The scenario that answers WITHOUT calling any tool — the 2026-08-19 production failure
— is one of its cases, offline and free. The page suite
(`tests/js/voice_page.test.mjs`) executes `web/voice.js` itself against a small strict DOM whose
element set is read out of `web/voice.html`, so a script reaching for an element the page does not
have fails there rather than silently at the roadside; `cargo test` runs it through
`tests/voice_page.rs`, which FAILS rather than skips when Node is absent. The fake is not a rubber stamp — it shares the real client's
request validation and ordering contract, and it records what was posted, so the API tests assert
the actual channel, content, and reply target that reached it. A handler that dropped a post,
posted to the wrong channel, or ignored the scope split fails those tests. The parts of the live
Discord client that cannot be exercised without a token — the URL, the `Bot ` authorization prefix,
the request body, and the payload-to-message mapping — are pure functions with their own tests.

**The page suite's scroll position is clamped, exactly as a browser clamps it**, and that is not
tidiness. `scrollTop` in a browser can never exceed `scrollHeight - clientHeight`; a fixture that
took `scrollTop = scrollHeight` at its word — which is how the page pins itself to the newest line
— modelled "at the newest message" as a whole viewport PAST the last row, so every question the
suite asks about following the newest line was being answered about a position that cannot exist.
It also left the anchoring assertion weaker than it reads: `getBoundingClientRect().top` is
`offsetTop - scrollTop` here and the restore is `scrollTop += top - before`, so "the reader did not
move" is algebraically forced for any height change at all — including a restore that scrolls past
the end of the content. The clamp refuses that, the anchoring test additionally requires the
resulting position to be strictly inside the range, and it carries a second negative control: the
same formula applied against a DIFFERENT element has to fail. `#74 scroll-test-strength`.

The safety tests were checked against deliberate breakage rather than assumed to have teeth. Four
mutations were applied one at a time and the suite was required to go red for each: removing the
bearer check in the MCP transport (3 failures), removing the channel allowlist in `src/ops.rs`
(3), removing the fence-forgery neutralization in `src/untrusted.rs` (5), and removing the
write-scope fence in the MCP dispatcher (1). All four were reverted; the suite is green.

### Versions

The version in `Cargo.toml` is the version of the server you are running, and
`CHANGELOG.md` says what each version contains. Check a deployment with
`vibe-talk --version`, the `version` field of `/healthz`, the first line of
`vibe-talk doctor`, or Settings' Server line on the page — all four report the
same number, and a test keeps them agreeing with the manifest
(`#2856 visible-vibe-talk-versions`).

Versions move on purpose (semver while below 1.0): MINOR for a feature or
behaviour change an owner would notice — the interface, the sync model, a
default, a removed setting — and PATCH for fixes. A removed setting is a
MINOR bump, and its changelog entry carries an upgrade note. The bump rides
in the change that earns it, or in a bump commit landed right after a batch:
a feature is not done until the version says it exists, so "make sure it is
at least X.Y.Z" is a statement about features. Bump `Cargo.toml` and
`CHANGELOG.md` together; the test above goes red when only one moves.
Release tags come later, with their own tooling.

### Looking at the page

Every test above drives behaviour. **Not one of them lays anything out**, so not one of them can
tell you the page looks right — the page's own suite says so about itself. That gap is not
theoretical: a single photograph of a real phone showed three defects the whole suite had
passed over, because a clipped paragraph and a control that reads as active on a dead call are
layout facts and a fixture with no layout engine has no opinion about them.

```sh
scripts/run.sh --screenshots
```

Photographs the app in the thirty-six states that look different — signed out, idle, live
call, muted, the agent's voice silenced, just after a hang-up, the end-of-call seam with its
disclosure open, the clear control armed, settings, the Discord view, a long transcript parked
mid-scroll, that same list with one folded answer opened among the closed ones, the moment a turn
arrives while the reader is up in the history, the desktop reading column at each end of its
range, and the two connection outcomes that used to look identical — a call suspended by the
phone, and one that really failed — a reply open in the list on a short target and on one longer
than the frame, one channel row picked out under the pointer, a step further back through the
channel, the earlier conversation restored from the server after a reload, a turn that was typed
rather than spoken, the control bar in each of its two homes, that same bar converted into a
text field, the bar packed with every button it has, a channel message that arrived because the
SERVER pushed it rather than because the page asked, a resumed call whose reconstruction was
only partial and says so, the channel picker on the bar with the history walked back several
pages, the channel pulled down past the point where letting go refreshes it, the channel with its
collapsed rows summarised instead of clipped, the channel filtered to what has not been dealt
with, the bulk clear saying how many it is about to take, the channel filtered by a quoted phrase
typed into the search glass, and the same summary mode when the
summariser FAILS — the row red, saying so in words, with the message still under it — at four
viewports: a tall phone, a
short phone, a small laptop window and a maximised desktop. It prints the absolute path of every
image so an agent can open them directly.

**Some states exist on one class of device and are captured only there**, and the run says so by
name. The reading column at each end of its range is DESKTOP ONLY, because `@media (min-width:
900px) and (pointer: fine)` is what puts a column on the page at all — on a phone there is no
column, no handle and nothing to photograph. The armed pull-to-refresh is PHONES ONLY for the
mirror-image reason: `has_touch` is set per profile, and a desktop context cannot have the
gesture. A scene that ran on the wrong device and passed would be filed as evidence of an
interface that device does not have, which is why `Scene.profiles` exists and why `--self-test`
checks the restrictions are still on the scenes that need them.

**Dark is the default, and that is not a preference.** This page is used on a phone in a car,
where the scheme is usually dark; the first run of this harness captured nothing but light frames,
because light is the browser-automation default — so every image was real and every one was of a
page nobody actually looks at. Contrast between the two speakers is exactly what does not survive
the swap. `--theme light` or `--theme both` when you want
the other one.

It costs nothing and needs no hardware. For the **live-call** states the conversation WebSocket is
replaced before any page script runs, and the mint request to `/api/v1/signed-url` is answered
locally, so those are reached without ElevenLabs being contacted. The microphone is Chromium's own
fake capture device, so `getUserMedia`, the AudioContext and the real capture graph all still run.

For the two **summary** states there is no page-local stub at all, and there cannot be: summaries
come from a conversation with the ElevenLabs agent and from nothing else, so a harness with no
vendor behind it cannot photograph a summarised channel. `scripts/run.sh --screenshots` therefore
starts `vibe-talk-mock-elevenlabs` — this repository's own loopback vendor, a real mint endpoint
and a real conversation socket — on the two ports above the server's, points the throwaway
config's `elevenlabs.api_base` at it, and passes the harness `--mock-control` so the states can
drive it. One asks for a working summariser and photographs the summarised channel; the other
wedges the same mock so it answers nothing, and photographs the **red** failed row. Those two
frames are therefore evidence about the real socket client and the real cache, not about a stub.
That is most of the remaining half of `#57 elevenlabs-mock`; the live-call states are what is
left. Both processes are stopped by the same trap, including on failure.

It stands up its own throwaway native server with `--fake-discord` on port 18091 and stops it
again, including on failure — it refuses port 8080 by name, because that is the live deployment,
and it refuses a `--port` that would put the mock on 8080 or on the CI container's 18081.

The two ways a screenshot harness lies are both closed, and both were verified by mutation:

* **Thirteen pictures of the same idle screen.** Every state declares what must be true of the live
  page before the shutter opens, and each is pinned to its OWN marker — the post-call shot checks
  for the seam labelled "new conversation", the armed shot for the word the control changes to. A
  state whose expectations do not hold fails BY NAME and is not photographed approximately. A
  further control rejects any expectation still driving a selector the interface rework retired,
  because a stale selector does not fail loudly: `getElementById` returns null and the run blames
  the page.
* **A picture of a page that never rendered.** A white rectangle is a valid PNG. Every capture is
  decoded (in the standard library — no image dependency) and rejected if it is too small, too
  few bytes, under sixteen distinct colours, or more than 99.5% one flat colour. The check sits on
  the only function that writes a file, so there is no second path that saves an unjudged image.

Some expectations are load-bearing beyond "did we get here". The opened seam must land ABOVE the
dock — its first capture caught it unfolding underneath, where it is invisible — so that state
asserts the explanation's bounding box clears the dock's top edge. That assertion was verified end
to end by reintroducing the bug in the browser and confirming the run refused.

`12-collapsed-long-transcript` is the other one, and it is here because a LINE CLAMP CANNOT BE
TESTED ANYWHERE ELSE. The page suite can check that `-webkit-line-clamp: 3` is declared on
`.body.clamped` and that the page puts that class on the right element; whether three lines is
really three lines is a rendering fact, and this is the only thing in the repository that measures
it. It measures the SAME message closed and then open — comparing the first open message against
the first closed one compares two lengths rather than two states, and passed for the wrong reason
at desktop width until it was fixed.

**The walk is a chain, and where that is a lie it has been made false.** Most of these states are
one continuous session on purpose — `04-muted` is a picture of the call `03-live-call` started, and
rebuilding it would be a fiction. What is not allowed is a state that inherits something it does
not photograph: `13-jump-to-newest` used to show a "Collapse all" chip opened by the scene before
it, while its own description says "the chip appeared", singular — and neither it nor
`12-collapsed-long-transcript` could be run with `--only`, because "there is already a folded
transcript on screen" was a requirement nothing stated. The three transcript states now build the
list they photograph, through one shared act, and `--self-test` checks that they still do.
`#74 scroll-test-strength`.

`scripts/screenshots.py --self-test` runs 52 controls for those checks offline, with no browser and
no server; `scripts/test-run-sh.sh` runs them as part of its own suite. Screenshots are written to
the gitignored `debug/screenshots/` and are never committed. Playwright and its Chromium are the
only requirement, and a missing one fails by name with the install command.

The harness is opt-in and in no default suite. It rebuilds the binary first, because `web/` is
compiled into it with `include_str!` — without that you photograph the last build's markup and
believe it is today's.

## Layout

```text
src/config.rs         configuration, environment overrides, secret redaction
src/auth.rs           bearer tokens, read vs write scope
src/access.rs         the access log: what one line says, and what it must never say
src/model.rs          Message/Channel types, snowflake ordering
src/discord/          the DiscordClient trait, the live HTTP client, the in-memory fake
src/discord/ratelimit.rs  Retry-After, the X-RateLimit-* buckets, and the bounded wait-and-retry
src/summary.rs        the extractive digest/preview helper (NOT a summariser: it also flattens
                      the agent's own reply)
src/retrieval.rs      semantic random access, behind the Ranker trait
src/untrusted.rs      the data-not-instructions boundary
src/ops.rs            the operations both front doors share: allowlist, fetch, transform
src/live.rs           bounded polling and adapter push, per-channel fan-out, replay, and SSE bodies
src/replay.rs         rebuilding continuity across a hang-up: the preamble, the budget, the fence
src/voice_bridge.rs   what a vibe-talk-v1 bridge says it accepts: the hello that offers resuming
src/probe.rs          the startup channel reachability probe and its failure taxonomy
src/diagnostics.rs    those same checks on demand, structured, redacted, and time-bounded
src/upstream_profile.rs  how long each provider operation and Slack Web API call takes, and how
                      big messages are: numbers only, for diagnostics and one line an hour
src/read_reason.rs    why a provider read was made: the page's word or the server's own
src/elevenlabs/       the SignedUrlProvider trait, the live client, the in-memory fake
src/elevenlabs/mock/  the loopback vendor: a real mint endpoint, a real WebSocket, a real MCP client
src/bin/mock_elevenlabs.rs     that mock as a process, for a browser or the smoke script
src/mcp/mod.rs        the tool manifest and per-tool approval policy
src/mcp/protocol.rs   JSON-RPC 2.0 and the MCP method set
src/mcp/transport.rs  the Streamable HTTP endpoint at /mcp
src/store/            the StateStore trait, the SQLite backend, the fake, the refusing one
src/summarize/        the Summarizer trait, the ElevenLabs agent summariser, the counting fake,
                      the cache key
src/agent_backend.rs  the slow-path seam
src/http/             router, handlers, and the access-log middleware
web/                  the app, served at / (plain HTML/CSS/JS, no framework, no build step)
tests/js/             the page's own suite, run from cargo test via tests/voice_page.rs
scripts/verify-deployment.sh   the one-command deployment check, local or public
scripts/smoke-agent.py         the manual, billed check that the AGENT really calls us
scripts/screenshots.py         photographs the app in every state, so an agent can SEE the page
scripts/slack_emoji_names.py   regenerates src/slack/emoji_names.tsv, Slack's standard emoji names
QUICKSTART.md         the six-step setup path, start to first conversation
```

### Why your own messages need a setting

Two accounts carry your words in a channel: the one this bridge posts as, and the one you type
into Discord with yourself. The channel view draws both as yours.

The first is free. A Discord bot token's first segment IS the bot's user id, so the server reads it
out of its own token and tells the page before the first message is drawn.

**The second cannot be derived from anything this server holds.** A bot's account has no
relationship to the human reading the channel — the token says what the bot is, not who you are.
So it is `discord.owner_user_id`, and until you set it your own messages come through as somebody
else's.

You can also set it without a restart: **Settings lists every account it has seen** and lets you
say which is which. That is the faster fix, and it is per-browser; the configuration setting is for
a deployment that would rather state it once.

### Your own messages start read

`#549 own-read-stored` (after `#536 mark-own-messages-read`). There is one read bit per message, the
server's Done mark. **Settings → Messages → Mark my own messages as read** (on by default) decides
where that bit STARTS for a message of yours: the first time this server sees it — pushed, polled,
relisted, read for a page, or posted through vibe-talk — it is recorded Done if the setting is on and
left unread if it is off. That is decided once per message and never again, so from then on it is
an ordinary message: **Unarchive** or <kbd>e</kbd> puts it back in the list, and it stays there
across restarts, relists and re-reads, on every device, in the to-do list and in every count.

Turning the setting off or on changes only messages first seen afterwards. **Apply to existing
messages**, beside it, marks read every message of yours whose first read state the server has
decided and that is not Done now — those first seen while the setting was off, and those you put
back — in every channel on the list (`POST /api/v1/own-read/apply`, write scope); the page asks for a
second press first, and its **Undo** puts back exactly what was marked. A read with the read token
writes nothing of its own: it answers as if the messages of yours it meets that are not decided yet
were decided then, and the next write-scope read, or the live feed, records them. When the settings
cannot be read, nothing is decided until the next sight. The marks this writes are kept under the
dismissal bound (`[storage] max_dismissals`) apart from the ones you make yourself, the oldest
messages' going first, so your own words never push out a Done of yours; the record of which
messages were decided keeps ten times that many, so a message of yours is decided again only once it
is older than every one it holds.

Yours are, in this order: the accounts **Who is who** calls you (and not the ones it calls anything
else), `[owner] user_ids` and every provider's `owner_user_id` (the page is told these as
`owner_author_ids`, and draws them as yours), and the account this server posts as or any message it
posted, unless `coding_agent_user_ids` names that account. A message is decided the first time it is
seen as yours, so one from an account you later call "me" is decided at its next sight.

### Read state, to the voice agent

`#649 voice-agent-tools` item 7. Every message line the read tools give a model (`recent_activity`,
`read_page`, `read_message`, `find_message`, `digest_channel`) says after the author whether the user
has marked it read on THIS SERVER, `| read` or `| unread`: Done on the voice page, or their own
message, the same record the page shows. A shown system message says `| system` in that place
instead (`#3468`), because infrastructure has no read state to report. Nothing about the chat
service's own read state is claimed. `recent_activity` and `read_page` take `unread_only=true`,
which counts and shows only the unread ones and leaves system traffic out whatever
`include_system` says; the tool descriptions make it the choice for "update me with any unread messages from
the last few hours". `mark_read` marks messages Done on the user's own quoted ask (see the tool
table), and the page's next read shows them Done.

### Your own messages, to the voice agent

`#438 voice-owner-identity`. The voice agent is told which messages are yours, so it does not read
you your own words back. Every message line a model reads — `recent_activity`, `read_page`,
`find_message`, `read_message` — attributes yours to the user instead of to your display name:

```
[1557… | 09:51 | exact 2026-10-22T13:51:00Z | the user (Ada Lovelace) <@900000000000000002>] how is the drift going?
```

and `recent_activity` says how many of a channel's messages are yours ("12 messages in the last 2
hours, 3 of them the user's own"). The system prompt and the MCP instructions say never to read
those aloud or summarise them back unless you ask, and to use them only as context for what the
coding agents answered. The mention token stays, so a reply can still notify you.

Your accounts are, together:

* every provider's `owner_user_id` (`[discord]` or a `[[providers]]` entry);
* `[owner] user_ids`, for any other account that is yours.

The account this server posts as is not counted unless `user_ids` lists it, though the channel view
draws its posts as yours: where the coding agents post through that same account (one bot token, or
one Slack app), counting it would mark every agent message as yours, and the voice agent would read
you nothing.

```toml
[owner]
name = "Ada Lovelace"        # how the agent is told a message is yours; unset, "the user"
user_ids = ["U0OLDACCOUNT"]  # other accounts that are yours, beyond each owner_user_id
```

A deployment that already sets `owner_user_id` needs only `name`. An author whose display name is
only an account number — a bridge that could not resolve the sender — is shown to the model as
`an unnamed account`, so the number is never read aloud as a name, and anyone else whose display
name begins "the user" is shown as `someone named "…"`, so no one can choose a name that reads as
yours.

### Who the coding agent is

`#323 slack-system-bots`. The channel view draws the coding agent's messages as the call
transcript's other speaker, full width and without its name. Which account that is, in order:

1. **Your choice in Settings**, which beats everything below, in every channel the account speaks in.
2. **An account `coding_agent_user_ids` names** at the channel's provider (a `[[providers]]` entry,
   or `[discord]`). Then no other bot is the coding agent.
3. **Otherwise, on a Discord-protocol provider, the one bot in the channel besides this server**,
   a guess that declines when there are two.

A Slack provider makes **no guess**: a Slack workspace's channels carry system bots, such as the
welcome bot a workspace move brings, Slackbot, and integrations, and the lone-bot guess drew a
welcome bot as the coding agent, nameless and in its colours. In a Slack channel every bot not named
is unclassified (`#3221 vibe-talk-full-width-messages`): its message still reads full width on a
phone, under a warning banner whose tap opens Who is who for that account, until the configuration
or Settings names it. Only your own messages and a bot you deliberately call another bot show
narrower on a phone. Slackbot is drawn as a bot although Slack's `users.info` says otherwise.

A coding agent that posts to Slack through a Slack app (a chat bridge, say) posts as that app's one
account, whatever display name each message carries. Name it once: in Settings, Channels, Who is who,
choose **coding agent** on its row, or put the id that row shows beside it into the Slack provider's
`coding_agent_user_ids`. `#488 slack-app-agents`: a choice in Settings is kept on the server with the
owner's other settings, so every device draws the account the same way.

## Running the tests

```bash
cd vibe-talk && make validate        # fmt, clippy/mypy, suites, DAG and Android evaluator controls
cd vibe-talk && make page            # just the page suites — seconds
cd vibe-talk && make validate-boxed  # adds PWA/offline-cache/screenshot browser checks under dagrun
```

`make validate` needs Rust, Node, and Python with mypy, PyYAML, Playwright, and websockets. The
Python packages type-check the operator and browser harness scripts; no browser binary, phone, or
external service is needed by the ordinary gate. The boxed gate additionally needs Chromium for
its PWA, offline-cache, and screenshot checks.

**Prefer `validate-boxed` locally.** It runs the same suites through `dagrun`, which gives each
step a wall and CPU timeout, a memory cap, and process-tree teardown inside a cgroup. That last
part is not a nicety: the screenshot harness starts a real server and a real browser, and the
teardown is setsid-proof — they are reaped with the step whether or not the script's own trap
fired. One that was not once ran for six days holding a port. The graph also caps `browser: 1`,
so two Chromiums can never run at once however many steps ask for one.

The graph is `vibe-talk/tests.dag.yaml`. `make dag-check` loads it without running anything.

## Known gaps

Beyond the security list above:

* **`GET /api/v1/diagnostics` has met no real vendor.** Both halves of it — the Discord checks and
  the ElevenLabs checks — have been exercised only against in-memory fakes. The classification it
  reports is the startup probe's, which is in exactly the same position; what a live vendor
  actually returns for each of those cases is still unobserved.
* `resolve` only searches the window it just fetched (default 50, max 100 messages). Older messages
  are unreachable; there is no pagination and no store.
* Ranking is lexical. It matches words, not meaning, so a paraphrase with no shared words will miss.
  The `Ranker` trait is the replacement point.
* **The only summariser has never met live ElevenLabs, and it is now the default path.** Every
  per-message summary is a real conversation with the configured agent; the extractive truncating
  fallback is gone. What has been exercised is the socket client against this repository's own
  mock, written from the same reading of the vendor's SDK — so the two agree with each other and
  not yet with the vendor. Until somebody runs it for real, the summary feature is unproven on
  every deployment, not just on the ones that opted in.
* **A deployment with no ElevenLabs credentials shows every long row as failed.** It starts, it
  warns, and it says so on the page — but the cache stays empty forever and there is no reduced
  service to fall back on. `summaries.model` is still recorded in the cache key and read by
  nothing, which is the last vestige of a selector that no longer exists.
* Nothing is answered from channel content on disk. The message cache, once an operator turns it
  on, keeps a copy and answers from it only with `serve = true` (see "The message cache"). Two short-lived copies are
  kept in memory for reading: read-aloud preparation reuses messages the page fetched in the last
  30 seconds (`#191 read-aloud-first-lag`), and the voice catch-up answers from each channel's
  newest window when the provider is slow (`#210 voice-catchup-speed`; see "The tools").
  Obeying `Retry-After` does not change that — it buys time, not quota, so a poll interval still
  spends one request per channel whether or not anybody is listening. That is why `discord.live_poll_seconds` still
  defaults to OFF and why an interval under five seconds is still refused outright rather than
  clamped. The summary cache is the one exception and it is a cache of DERIVED text, bounded and
  purgeable — see "Durable state". The two copies in memory named above are not the only channel
  text held there, and the storage purge clears only those two; "How an operator purges it" lists
  what it leaves.
* **`Retry-After` is handled; the status code and the absence of a queue are what is left.** A 429
  is parsed (body `retry_after` in fractional seconds, the `global` flag, and the `X-RateLimit-*`
  headers), waited out and retried, bounded at four attempts and thirty seconds; a bucket known to
  be empty is not spent; a global limit stops every channel rather than one. See "Discord rate
  limits". Two things are deliberately NOT done: **the exhausted case still reaches an API caller
  as HTTP 502**, not as a 429 with a `Retry-After` of its own, because the error-to-status mapping
  in `src/http/api.rs` was left alone; and **there is no queue** — a request that runs out of
  budget is over, not deferred to be sent later.
* **Discord Gateway latency needs a live rollout measurement.** Local WebSocket tests cover the
  bot handshake, delivery to the live feed and cache, and session resume. Upon rollout,
  `vibe_talk::cache::arrivals` logs `lag_ms` and `scope` for first arrivals with `source=push`.
* **Whether the vendor honours a replayed transcript is UNVERIFIED.** `#46 conversation-replay`
  is complete on this side — the budget, the fencing, the four honesty states and the transport
  switch are all tested — but no billed run has yet confirmed that ElevenLabs puts the payload in
  context for the first agent turn. `scripts/run.sh --smoke-agent --replay-check` is the check;
  it has never been run against a live agent. That is why `replay.enabled` defaults to false.
* **No real bridge has taken a `replay` frame yet.** `#331 resume-on-websocket` defines the frame,
  the hello that offers it and the acknowledgement, and holds this server and the page to them
  against `FakeVoiceBridge`; a deployment's bridge must still implement them, and until it lists
  `replay` its owner sees Resuming disabled with "has not said it takes a recap" or "does not take a
  recap".
* **The replay budget is a guess.** 6000 characters and 40 turns were chosen, not measured. The
  payload is billed per call.
* **A contextual update reaches the agent only while the app is open.** The conversation socket
  belongs to the browser, not to this server (see "Live push"), so closing the tab ends the relay
  even though the server keeps ingesting.
* The web app has no service worker and no offline mode. It keeps a bounded snapshot of recent
  channel rows in `localStorage` (see "Saved messages on this device"), but the page itself
  cannot load without the server.
* **The MCP endpoint has never been driven by a real ElevenLabs agent.** It is tested against the
  protocol as written and against `curl`; the registration steps above are from the vendor's
  documentation, not from a completed round trip.
* **Signed URLs have never been minted from live ElevenLabs.** The endpoint, the header, and the
  response shape come from the vendor's current documentation; everything below that is tested
  against an in-memory ElevenLabs that can refuse, and against a loopback HTTP server that proves
  the key is sent as a header. The first live call will still be the first live call.
* The app decodes PCM only. If an agent is configured to emit µ-law or MP3, the page says
  so and stops rather than playing noise — it does not transcode.
* **Press-and-hold on the talk control does not offer hang-up**, and `#43 typed-input` asks for it
  as a possibility rather than a requirement: it is worth doing only if a true *pause* exists, and
  whether one does is still open — see `#40`. Mute is what stands in for a pause today, and hang-up
  is its own control in the pane. Deferred deliberately, not dropped.
* **Whether a typed `user_message` is echoed back as a `user_transcript` has never been observed.**
  The app assumes it may be and suppresses a matching transcript for ten seconds; one
  billed `--smoke-agent` run would settle it, and that run has not been made.
* **Whether ElevenLabs implements `contextual_update` at all has never been observed**, and two
  features now depend on it: `#46 conversation-replay`'s default transport, and `#73
  mute-is-invisible`'s announcement that a mute is deliberate. The page's half is tested offline
  against the mock vendor, which *models* the event — the model being this repository's belief
  about the contract, written where a test can state it, and not evidence of anything. Whether a
  real agent accepts the frame, and whether reading it actually stops it asking "are you there?",
  takes one billed `--smoke-agent` run that has not been made.
* The app captures the microphone through a `ScriptProcessorNode`, which is deprecated
  (though universally supported). Moving it to an `AudioWorklet` would mean a second asset for no
  behavioural gain today.
* The legacy HTTP+SSE MCP transport is not implemented. A client that cannot do Streamable HTTP
  cannot connect.
* No MCP resources, prompts, sampling, or logging capability — tools only.
* No `Mcp-Session-Id`, therefore no server-initiated notifications and no `tools/list_changed`.
  A configuration change is picked up by restarting, and the client re-lists on its next connect.
* This crate is intentionally outside the repository's Rust workspace and is not part of
  `make check` / `make test`; it has its own CI workflow.
* **A direct Discord bot still cannot reach Discord's read state.** Discord shares it with
  clients, not with bots — no ack route, no read-state field on the channel object, no
  `read_state` in the gateway READY payload. The evidence and code anchors are in
  `ai_docs/UNREAD_STATUS_20260819.md`. A compatible provider bridge may expose the separately
  configured `/upstream-read` capability, but that does not turn vibe-talk's own `/read` record or
  its Done/archive state into provider state.

## License

MIT, as with the rest of the repository.
