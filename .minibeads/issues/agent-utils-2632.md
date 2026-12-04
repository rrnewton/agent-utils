---
title: 'vibe-talk-thread-unread-count-one-fold: a thread''s "N unread" is one fold over the page''s read state, pushed locally to every surface that shows it'
status: closed
priority: 1
issue_type: bug
assignee: mu-unreadcount
labels:
- vibe-talk
- ui
created_at: 2026-11-30T20:51:20-05:00
updated_at: 2026-12-04T07:30:00-05:00
closed_at: 2026-12-04T07:30:00-05:00
---

# Description

The owner, 2026-11-30: "some paths do NOT update the thread "N unread" count when I mark messages in the thread as read. If I am in thread view and have the thread unpacked... pressing 'e' ... did seem to update the count in the header somewhat quickly. But on this thread I pressed read on two messages while drilled into the intra-thread view then pressed escape to jump back out to the thread list view and the card STILL said 2 unread. I waited for a while and it did not change on its own. This update (to the result of a FOLD over state) should be updated by a push-event in the client without any polling or any remote network round trips."

Step 0 (mu-unreadcount, on current main) found the count computed independently in several places, most of them reading a server scalar frozen at serve time instead of the page's own read state:

- The thread-list card, the side card and the thread header card all read `sideCardUnread` (`vibe-talk/web/src/view/channel/sidecards.ts`): the root record's `unread_count` first, then the thread summary's `unread_count`, and only when neither is a number the held tally. A local mark-read flips the store's read set (`canon.dismissed`, via `markDoneIn` in `vibe-talk/web/src/core/channels/done.ts`) and the held tally drops to zero, but the frozen scalar still says 2, so any redraw of the card still says 2.
- The Main "M unread" chip reads a second copy of the same server-first rule in `rootReplyState` (`vibe-talk/web/src/view/channel/replycounts.ts`): the record's `unread_count`, else the summary's, else the held tally.
- The thread-list label's total reads a third copy: the channel summary's `unread_reply_count` as last served (`channelSummarySeen` in `vibe-talk/web/src/view/channel/threadlist.ts`).
- The one fold over the page's own read state already exists and is the only copy that follows a local mark at once: `replyTallyOf` (`vibe-talk/web/src/core/channels/tally.ts`, held unread by `stillToDo` over the read set) plus `unseenRepliesIn` for replies reported but not held. The picker badges reuse `sideCardUnread`, so they inherit whichever rule it holds.

Why the intra-thread mark-read plus Escape path misses the card, on top of the stale scalar: while drilled into a thread, every pass over the rows repaints the header card from the tally (`paintThreadCards` in `vibe-talk/web/src/view/channel/channelrows.ts`), so the header follows quickly. Escape back to the thread list restores the held card DOM (`vibe-talk/web/src/view/channel/channelviews.ts`) and the only unread sync, `syncUnreadReplies` (`vibe-talk/web/src/view/channel/threadstrip.ts`), returns at once unless the view is Main — for the threads view nothing re-reads the fold, and with the server-first rule even a re-read would still say 2. No polling and no server round trip may be the fix: the update is a local read-state change event.

Overlap: `replycounts.ts` and `app/main.js` are also touched by #2618 vibe-talk-reply-dot-gathers (mu-replydot); the read-state lanes #2623 (mu-readback) and #2624 (mu-chunknav) are adjacent. Coordinate before stacking.

# Design

- One derived value per thread: a single fold over the page's own read state (held unread from the tally, plus reported-but-unheld replies as new), living with the tally in `core/channels`. The server's `unread_count` stays what it is — an input the fold reconciles against (through the exact reply count and the reply gaps), never the answer a surface reads directly.
- Every surface that shows the count — the thread-list card, the side card, the thread header card, the Main chip, the thread-list label total and any badge — reads that one fold and re-renders from a local read-state change event (the flip `markDoneIn` already makes, and its take-back on a failed write). No polling, no network round trip for the update.
- Returning to the thread list (Escape included) re-renders the cards from the fold instead of restoring their counts from held DOM untouched.
- No new page constant is expected; if one proves necessary it gets a `TUNING_BANDS` entry in `tests/js/page/fixture.mjs` in the same commit.

# Acceptance Criteria

- A walk with a thread holding 2 unread: drill into the intra-thread view, mark both read (once with 'e', once with the Read button), Escape to the thread list. The card shows 0 unread at once, with zero network requests between the mark and the card update (counted). The same for the thread header and the Main chip. Event or condition waits only (rule 346).
- Negatives on main's page: the card stays at 2.
- The UI matrix (light/dark, phone/desktop, keyboard open/closed, Discuss open), BUILD.txt with the tree and the bundle fingerprint, and a fresh advisory design-review subagent on the stills (ui-rules R1-R17 cited).
- All `tests/js` pass (`node --test 'tests/js/**/*.test.mjs'`, fail counts checked); local fixtures only, never the live page or a live-server request.

# Notes

Owner report 2026-11-30 (6:44 PM ET), liaison spec 1368; the owner's DRY rule (6:41 PM ET) is the reason the copies fold into one. Related: #222 unread-replies (the fold and the server counts it reconciles), #1986 (the server counts on the root record and summary), #306 done-stale-across-views (read-state copies following a mark at once), #2618, #2623, #2624.

## Resolution

[claude-opus-5-5, cl-flaketriage] Closed 2026-12-04. The fix landed on main as ee7c3ba17 ("vibe-talk: a thread's unread is one fold over the page's read state, on every surface (#2632)"). `threadUnreadOf` in `core/channels` is now the one fold. The server's `unread_count` seeds it through `canon.unreadSeeds`, and local held flips move it from there. The card, the thread header and the Main chip move at once on a mark inside a thread, with no round trip. `syncUnreadReplies` rebuilds the thread list's cards on a local read-state change, including the return by Escape. The issue file was filed in 35cdda047. No other commit on main names #2632.

Deploy: vibe-talk release ee7c3ba1 went live at about 10:55 PM ET on 2026-12-03. Its build finished at 10:55 PM ET, and the deploy history's line, written when the deploy starts, says 10:53 PM ET. The 15-minute watch exited 0. It counted 0 app errors or panics, 0 hint panics, 0 shim errors and 0 restarts.

The owner's real page load: the liaison verified it at 7:25 AM ET on 2026-12-04. The page made GET / and then loaded the bundle `voice.7cfe3b1e`, with 0 errors. That page was served by the later release 01d39782, whose deploy started at 3:54 AM ET and whose watch exited 0. That release still carries this change:
- ee7c3ba17 is an ancestor of 01d39782.
- The fold's files (`core/channels/tally.ts`, `core/channels/canon.ts`, `view/channel/sidecards.ts`, `view/channel/threadstrip.ts`) are byte-identical in the two commits.
- Only two later commits edit this commit's files: e94aaa9ea and 4a38eb2ed, both #2617. They add the jump-target landing to `app/main.js`, `replycounts.ts` and a view test, and change none of the unread-count lines.
- The bundle name `voice.7cfe3b1e` is embedded in release 01d39782's binary and not in ee7c3ba1's.
