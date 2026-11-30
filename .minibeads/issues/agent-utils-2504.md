---
title: 'search-ask-floor-counts-cards: with no view gaps, the server ask floor, olderOutsideDates and the Searched back-to sentence read the oldest placed far card as loaded'
status: closed
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-29T00:07:00-05:00
updated_at: 2026-11-30T10:29:00-05:00
closed_at: 2026-11-30T10:29:00-05:00
---

# Description

`olderwalks.ts` `oldestLoadedMs` returns the first `isMessageRow` row of `#discord-log`. Placed far cards are drawn by `discordNode`, which marks them searchable (channelrows.ts), so they count as "loaded". When the view has no gaps, `serverAskBelowMs` falls back to that value.

A refined query:
- The reader types "kes", the server answers, and far cards stand.
- They then type "kestrel". `schedule()` does not render for a non-empty key, and `run()` calls `pathFor` before it renders (core/search/server.ts). So the old cards still stand, and `below` is the oldest old card.
- The server is never asked for "kestrel" hits between that card and the window.

Same root:
- `olderOutsideDates` (`#2425`) compares the date window with a card's time.
- The "Searched the N loaded … back to …" sentence (searchrows.ts) names a card's date.

This existed before R4. R4's code avoids it only when gaps exist.

# Design

For the no-gap fallback in `serverAskBelowMs` and in `olderOutsideDates`, use the oldest HELD row: `viewOldestMs()`, or skip `data-server-hit` rows. Do the same for the "Searched … back to" sentence.

# Acceptance Criteria

- A refined query with far cards standing asks the server below the oldest held row, not below the oldest card. A walk or unit test checks it, and it fails on main.
- `olderOutsideDates` and the sentence read held rows only.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review f1ec, N4 (LOW-MEDIUM; plausible, the path read but not run).

Related: `#2426`, `#2425`.

## Resolution

Fixed on main as 61709a2ff. It landed together with `#2503` (472565284) from one owner gate on 239ca43c2: pass, 251 steps, nothing failed, incomplete or known-red, reload_place included. Live since 10:12 AM ET on 11-30 (release 47256528), with the 15-minute watch.

The cause, as filed:
- `oldestLoadedMs` (olderwalks.ts) took the list's first message row as the oldest loaded, and a placed far card (`data-server-hit`) is drawn as one.
- With no view gaps, `serverAskBelowMs` fell back to it. So a reader who paused on "kes" (fifty far cards up) and typed on to "kestrel" asked the server only below the oldest card. Nothing came back there, and all fifty older matches went ("0 of 50 loaded").
- The step back at the list's head named the card's minute, and so did "outside your dates" and "Searched … back to …".

The fix: `oldestLoadedMs` skips rows carrying `data-server-hit` (far cards and other channels' quotes). All of its readers now read held rows only: the server's ask floor, `olderOutsideDates`, the step back, and the "Searched … back to" sentence (through searchrows' deps).

The acceptance criteria:
- The R4 walk's new `refine` scene, phone 412, desk 1280 and desk2 1920, read in UTC; 3 of 3 runs on the gated page, and in the post-deploy guard:
  - with "kes" up, the step back says "Search before Jan 6, 04:10 AM" (the oldest held row's minute), and says the same with the cards gone;
  - "kestrel" typed on asks below the oldest held row (1767672600000), not below the oldest far card (1767609600000), and all 50 cards stand after its answer.
- It fails on main's page: "phone-412: with the far cards up the step back says 'Search before Jan 5, 10:40 AM', not 'Search before Jan 6, 04:10 AM' (the oldest held row's minute)". The fix taken back (the skip removed) fails on the same line.
- `olderOutsideDates`: a date window typed with its answer held is judged against the held rows. after:2026-01-06 is offered ("Search before Jan 6, 04:10 AM"); after:2026-01-07 reads "Before Jan 6, 04:10 AM: outside your dates". This step is a guard only: `#2507` drops the far cards outside the window at once, so it cannot fail on main.
- Owner-UI matrix, refine cells (phone and desk, light and dark, before and after; keyboard up on the phone, Discuss open on the desk):
  - After: the far cards stand under "No match in the 50 loaded messages; 50 older matches shown below."
  - Before: "Searched 50 messages … None match.", "No more hits on the server", 0 far cards.

Post-deploy guard, LOCAL, fixtures only (shared with `#2503`):
- The page was built from an export of 472565284. Its fingerprint is 3dbb75dc909f52bc, the gated page's, and the change's 4 files are the gated blobs.
- The deployed binary (release 47256528), copied to scratch, carries the passive seam's class (53 times) and both of its wordings.
- All rc 0, from 10:17 to 10:26 AM ET on 11-30:
  - the R4 walk (refine, threads-reply and no-threads on every profile, with the counts and words above), two_column, search_scroll, search_hits_pinned, server_hits, filter_walk_note, search_date_filter, search_unmatched and search_gap_press;
  - islands_server and reload_place, both on the deployed binary.
- The walk's log also holds 4 "connection reset by peer" traces from the local fake server: the browser drops idle connections as a test context closes. The gated runs hold the same (6, 6 and 4).

Unverified:
- The "Searched … back to" sentence is not asserted on its own. It reads the same `oldestLoadedMs` as the step back, which the walk asserts.
- Real devices: not run.
