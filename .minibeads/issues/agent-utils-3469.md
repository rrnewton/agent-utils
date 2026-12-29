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

## What this slice decided, 2026-12-28 ET

[galaxy-preview] One central client owns the flagged routes and an epoch, so the page has exactly one place that knows what `include_system=true` means: it appends the flag only while traffic is shown, strips any copy a caller wrote while it isn't, and discards an answer whose epoch moved on the wire, success or failure alike. Documents' discussion-root search opts out by name rather than by accident, and the pin records stay raw, since that route excludes system traffic always. One reaction serves the reader's own change, a synced arrival and a capability arriving late, each calling it only where the effective state moved; the capability doesn't read where it stands, inside client-config before the channel list settles, but it owes the channel its read itself through the reopen owner — a cold review showed sign-in doesn't always owe one, since an offline reopen can spend its read first — and it ensures the pins either way. Plain channels lose their rows where threading ones keep the ordinary ones, since there's no cover to keep a plain list honest under.

**The third state is a question, not a flag on the row.** `rowIsRead` says no for infrastructure and `rowIsUnread` beside it carries the binary consumers, while `threadUnreadOf` returns early for a system thread and `unseenRepliesIn` stays physical. Fold read leaving a system row alone shouldn't refuse the reader's own hand, so Shift+O folds it without marking it and Shift+E folds and stops with its own words, on the same reasoning as manual read-aloud. Thread entry follows nothing-unread where the thread is held whole, and lands on the first layout box where boxes stand, since the reader opened it on purpose. The reply bypass is the one place the central dismissal filter gives way: the server surfaces a joined thread before it answers the send, so the stamp this page holds is stale by construction, and only a confirmed send passes `{answered: true}` while the reconciliation takes the local Done back where the server stored nothing.

**An older server keeps the choice and refuses the switch.** Disabled, unticked and saying why where it stands, copied from Resuming, because a live ticked checkbox there would promise a clear feed that server can't give. Deploy order is still server-first, and the changelog says so: the flagged CLI tools refuse a server without the capability since 0.34.0, which no gentle page makes up for.

Evidence stands in three layers rather than one. Page tests drive autoplay both ways, fold-read, the unread keys and chip, counts beside an ordinary thread showing the inference the guard withheld, and a late answer frozen before the toggle, both directions; the browser walk seeds a genuine weekly thread the real server classes from its title, checks the server's answers before opening a browser, and drives Messages, hiding, refetching and an older server made by dropping one config field. The stills can't prove timing, focus order or live behaviour, and they skip R16's keyboard and Discuss halves on purpose: the switch is a checkbox in Settings and the thread is a channel row, while Discuss excludes system traffic always. Named rather than fixed: the unreads unpack scope stands infrastructure open, and thread presence has one residual the page can't settle alone, a channel whose only thread is system traffic too far back to have been read, which looks just like an ordinary thread back there until the first fresh read.

**A cold review of the first cut found the epoch holding and thirteen acts answering in another state, and all thirteen are fixed rather than named.** The shape was the same each time: the toggle dropped what a read proved, and something started before it — a transcript day's follow timer, another channel's side choice, the arrival baseline, a dismissal the server stored nothing for and the bookmark slide it staged, a pin answer at the write's own revision, a stream started in a pocket, a search note's key, a summary in the UI record — could put the old state back or claim it still stood. Two decisions are worth keeping. Infrastructure isn't arrival news in any channel, because `newestId` turned out to be pure arrival bookkeeping, so the plain-channel limitation the first cut named wasn't a behaviour worth choosing; and the epoch bound is per physical attempt, reported through `asking` each time, with an abandoned read's replacement hard-bounded and its hold redrawn while its number deliberately stays, so a late replacement won't land over the toggle's own reset. Three of the review's harms were narrower than stated and the comments say so: the server's own marker guard usually refuses the cross-channel case, the plain late-capability blank needs a timeline read earlier in the session, and stale thread presence costs search wording rather than thread UI. Hide read also isn't live behaviour to claim — a saved Hide loads as Fold since #1168 — so the docs say the predicates answer not-read and stop there. The tests stage each act so the old code would show it, transcripts and the client on fake clocks where the page can't reach a timer, and the fixture learned to hold a pin answer after the server took the write, since holding the request couldn't reproduce the bug.

**Condor blocked the refusal fix, and the fold builds the credential rather than patching the clear.** A session in `core/api/credential.ts` owns the generation every transport captures and the code table that separates `unauthenticated` from the scoped 403s, so the streams, the speech fetch and the thread-pin records answer to the same refusal the REST client does; a scoped stream stands down without being remembered as a server without it. `forgetReadSurfaces(how)` is the toggle's list shared, and `forgetCredential()` stops the session's activity before it clears that list beside Discuss, Documents, glossary, summaries, labels, pop-outs and prepared speech. The reader's own device state stays deliberately — bookmarks, stars, coverage, folds, drafts — while the channel directory, client-config's deployment facts and a live voice call are named residuals in the 0.43.2 changelog.
