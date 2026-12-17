---
title: 'vibe-talk-sparse-loading-program: one incremental loading strategy for the channel window, made the default and the only one, with islands and an O(1) Newest'
status: open
priority: 0
issue_type: feature
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
- performance
- scroll
created_at: 2026-11-27T19:55:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

The program that moves the channel window onto the sparse incremental loading design (owner requests 383, 384, 386 and 387; the approved design note in the harness repository, `plans/2026-11-26-vibe-talk-sparse-incremental-loading-design.md`). Only its first slice, thread placeholder boxes (#2385, S-t2(a)), is live.

Owner, 2026-11-27, verbatim:

- 7:15 PM ET: "Ok keep driving this without pause until it is implemented, tested, and shipped live for me to test."
- 7:24 PM ET (lag): "Pressing reply and popping open the reply window should be 100% LOCAL AND INSTANT... client<>server sync should be more background and asynchronous."
- 7:39 PM ET: "Well the old version of "Windowing" was completely broken when I turned it on so I turned it back off. we're looking for the new smart/incremental loading to become DEFAULT not maintaining multiple strategies. Also even on desktop I think 5000 messages is too large a target to load. The loading should be incremental and small. If we scroll back and back and back and load tons of messages then eventually it would break off into a "separate" island... keeping a contiguous region around our farback scroll, and keeping a small window of most recent, but losing what's inbetween. Jumping to "newest" should still be fast and constant time."

Where things stand on main (2026-11-27):

- Two loading strategies exist. The default holds a dense newest suffix (phone 300, desk 5000 messages as data) and mounts every held row; the windowed strategy (#1846, the `windowed-lists` device setting) mounts a render window over the same suffix. The windowed strategy is off by default and the owner found it broken when turned on.
- The owner's freeze reports show about 80 screens of mounted rows and hundreds of long freezes (#2427).
- A link to a message older than what is held walks at most five pages and then gives up in words.

# Design

ONE STRATEGY. The sparse design becomes the default and the only loading strategy for the channel window. The old windowed toggle and the load-and-trim path are retired, not kept beside it.

The residency model (owned by this program; other lanes build on its interface):

- Per channel and view, the page holds a small ordered set of islands: dense stretches it truly holds as data. Between islands are gaps it does not hold.
- The newest island is small: a bounded window of the most recent messages, not thousands.
- Scrolling back grows the island the reader stands in. When a reader scrolls far back, that island breaks off from the newest one: the page keeps a contiguous region around the far-back position plus the small newest window, and drops what lies between. The dropped stretch becomes a gap, drawn as height placeholders or a crease, never silently removed from the scroll height.
- Newest is O(1): it jumps to the resident newest window. It never re-fetches the middle and never walks history.
- Residents that must stay held while they are in use (pins): the row being read, a jump or link target, search hits while a search is open (#2422), the speaking row, the selection and the reply being composed.
- Only the reader's band plus a prefetch margin is mounted as DOM; everything else is arithmetic (heights in arrays, owner request 386).
- Eviction drops whole stretches farthest from every pin first, never a pinned one.

Slices, each its own gate, landing and deploy (no big-bang), each owner-UI fast track:

- (0) Search hits pinned while a search is open: #2422, owned by another lane; consumed here as the first pinned residents.
- (1) S-t1: per-reply heights for threads (the server's layout read for one thread: id, size, flags per reply, before the bodies), finishing #2385's open half.
- (2) A channel height vector from the server: a layout packet first (ids, heights, the collapsed bit) on the timeline answer and as its own chunk read, answered from the server's copy only.
- (3) Sparse residency: islands with skeleton boxes for countable gaps and a crease for uncountable ones, an anchor-held fill, a small newest window, the island break-off on deep scroll-back, and an O(1) Newest.
- (4) Message links always work: an instant box at the target, the target fetched first with one `around` read, context streaming outward, the target never moving (owner request 383).
- (5) Search hits and links as pinned residents of the same model.
- (6) Retire the old windowed toggle and the load-and-trim path; the setting keys stay readable only so a stored value cannot break the page.

The interim held-rows cap of #2427 is built as this program's residency layer, against an interface this program owns and reviews.

Owner choices (defaults as set by the liaison; the owner may veto any):

- O1: skeleton-first paint, yes, across the whole app.
- O2: sticky-bottom follow is a setting, default off (owner rule 370 as landed in #2230).
- O3: a first fill of about 10 messages each way around a target.
- O4: every timeline request carries what the page already holds, so the server answers only the difference.

Rules every slice keeps:

- No Y-axis disruption: the row being read moves at most 0.5 px on every frame of a fill (1.0 px where placement is on whole pixels), except for the reader's own act (owner rule 370).
- Every new server read answers from the server's own copy and schedules any fill behind the answer (the state-sync matrix classifies it).
- Reply open and other local acts never wait on the network (owner, 7:24 PM ET).
- Decisions live in pure modules with unit tests and no DOM; the renderer is a projection (owner request 387).

# Acceptance Criteria

- Exactly one loading strategy on main: no windowed setting, no load-and-trim path, no second code path selected by a device setting. A stored old setting value changes nothing.
- On a 5,000-message fixture channel through the real server router, phone 412 and desk 1280: the mounted row count depends on the viewport and caps only, and the held message count stays within the small residency budget at every step of a long scroll-back.
- A long scroll-back breaks off an island: the held set is the region around the reader plus the newest window, with a gap between them drawn at its height; Newest then lands on the newest window with zero timeline requests.
- A link to message 2,500 of 5,000 lands its row with exactly one timeline request, and its top moves at most 0.5 px across the whole fill.
- Countable gaps draw one box per message at its layout height; an uncountable gap draws a crease; no presentational spacer stands for unloaded messages.
- The rule-370 traces stay green with the new strategy: load, fill above, trim, arrivals, own sends, phone and desk.
- Counting checks only in gating (requests, rows, pixels moved, operation counts); no wall-clock budget (owner rule 346).
- Every UI-visible slice: owner-UI screenshot matrix (light and dark, keyboard open and closed, phone and desk, Discuss open), before and after, `BUILD.txt` naming the exact tree, reviewed before its owner gate.

# Notes

Filed by cl-loading at the coordinator's request (2026-11-27), issue file only. This lane takes the program over from the previous client performance lane, which becomes advisory.

Related: #1846 (windowed rendering, superseded as a separate strategy by this program), #2239 (windowed coverage shift), #2292 (windowed composer foot, closed), #2385 (thread placeholder boxes, slice S-t2(a) live), #2422 (search hits pinned, slice 0), #2427 (interim held-rows cap built as the residency layer), #2428 (reply open instant), #2429 (typing lag).

## Progress (R5a, 2026-11-30)

R5a, the channel layout route, landed as f62f975d5. Its owner gate was --all on 0bce0593: 372 of 373 passed. The one red, search-typing-stays (the `#2463` signature), passed its liaison-approved solo rerun. Live since 1:02:28 PM ET on 11-30, with a clean 15-minute watch. The page does not read the route until R5b.

What it is:
- `GET /api/v1/channels/{id}/layout?view=main|flat&before=<message id>&limit=<n>` (2,000 by default, 5,000 at most).
- It answers one chunk of the view's messages, newest first, as parallel arrays: ids, creation times as deltas, UTF-16 length, lines, an author index and a 16-bit flag word.
- The flags are long, attachments, root, done, partial, bot, noise, blank and reacted. Bits 9-15 are reserved as 0; the contract caps a word at 511, and the browser validators refuse more.
- Beside the chunk come total, total_exact, newer, more_before, reaches_start and an as_of watermark.
- Held: answered from the server's copy alone, with no provider call begun (`tests/state_sync.rs`). Nothing is written.
- A copy that may not answer for the view gives total null, never 0.
- A position that is not of the view gives 404: unknown, another channel's, a reply Main does not list, or a transcript's.
- Main on every shape. All is a bridge's Flat scope, or every message held for Slack and Discord. Transcript threads are left out of rows and counts.
- total_exact follows the cache's claims: covered from provider time 0 with the newest end's band listed. On the live instance, which runs a full-history backfill, it turns true per view once the backfill reaches that view's start. An age-limited copy is never exact.

Cost, counted and never stored, in SQLite steps (load-invariant):
- 5,000 messages: Main total 15,037, newer 7,574; All 15,032 and 7,566.
- 50,000 messages: Main 150,037 and 75,074; All 150,032 and 75,066.

Post-deploy guard (local, fixtures only), on the deployed binary copied to scratch:
- A route probe with 1,200 seeded messages (and the fake's own 15): the ids newest first, an exact total, a chunk below message 600 with newer 600, reserved bits zero, and the 404 and 400 cases.
- The walks: R4, two_column, islands, link_island, residency, reload_place, islands_server and thread_layout_server all rc 0.
- search-typing-stays went red once (+87.00 px on the same row as the gate's red) and passed on the next run (`#2463`).

Still open:
- R5b, the page projection: gaps at their real height, boxes on the reader's band only, and the rest as one worded item at its summed height (liaison 1331). It waits for the owner's answer on a scrollbar proportional to the whole history (Q3).
- R5c, a skeleton-first cold open: Main and All first, as sequencing.
- When R5c lands: follow-up issues for Documents, the threads list and Discuss (liaison 1331), with the model kept general.
- R6 (the dataReachBack rename and the trim) goes alone after R5. Related tests: `#2599`, `#2603`.

## Progress (R5b count, 2026-11-30)

The R5b count landed as 1e3b5074b (gated 7c5aa7d76; the owner gate's one red, read-aloud-blocks-browser, passed its solo rerun on liaison 1360's condition). A gap the page could not count itself now says "N messages not loaded" (or "N+" while the server's copy may not hold the whole history), counted from R5a's layout route, asked once per gap's edges. Main inheriting All's gaps was not walked in the count step; the HEIGHT step's walk covers it.

[spacecraft-preview] The programme is mostly live, and the issue needs its
checklist brought up to date rather than another slice. Landed: #2422 search
pins (aace00b30c), #2427 residency (3c5da567d0), S-t1 thread layout
(ae182bb0ce), R1 one strategy (2c2a8811a7), the around read (99a3399b13), R2
islands and an O(1) Newest (0b5e64b770), R3 links (be48d159c0), R4 search
islands (c6a36d042a), R5a channel layout (f62f975d5b), R5b count and height
(1e3b5074b2, 4482bf6432, a3f84a96cd), #2617 stay-put (01d39782c2) and #2862's
Lazy/Balanced/Eager tuning of the one strategy (5b7589322a).

Two clauses were redirected and should be struck. A gap is one dashed box at
min(actual height, one median message) with its count, per the owner on
11-30, not one box per message; and R1 deleted the render window on purpose,
so every held row is mounted and residency bounds the list.

Still owed:

- R5c, a skeleton-first cold open for Main and All, and the Documents, threads
  list and Discuss follow-ups, which weren't filed either.
- R6, the dataReachBack rename and trim. It still defaults to 300/5,000 beside
  a residency budget of hundreds, and #2599/#2603 are closed, so nothing
  blocks it.
- #2620, where a second link newer than the standing island never lands.
  placeStretch has no disconnected-newer case, so "links always work" isn't
  true yet.
- O4 (a timeline request carrying what the page holds) was never attempted,
  and no layout packet rides the timeline answer; the page reads R5a's route
  separately for gap measures.
- The stated proof scale. The real-router walk seeds 1,200 messages and
  residency 400, not 5,000 with a link to 2,500.
