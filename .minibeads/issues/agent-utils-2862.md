---
title: 'vibe-talk-windowed-lists-setting: name the one loading strategy "Message loading" and give it a per-device Lazy, Balanced or Eager choice'
status: closed
priority: 0
issue_type: feature
assignee: lane-2862
labels:
- vibe-talk
- owner-ui
- performance
created_at: 2026-12-06T20:24:00-05:00
updated_at: 2026-12-06T22:30:00-05:00
---

# Description

[claude-opus-5-5] The owner asked for two things on 2026-11-20 (exact words in Notes): a better name than "Windowed Lists", and a setting for how eager or lazy loading is.

Where main stands (2026-12-06):

- The "Windowed lists" switch is gone. `#2426 vibe-talk-sparse-loading-program` R1 (2c2a8811, 2026-11-27) retired the separate render window after the owner said on 11-27 that the page should have one loading strategy, not several. Nothing on the page is labelled "windowed" any more, and a stored `vibe-talk.voice.windowed-lists` key changes nothing.
- The one strategy that remains is incremental, but how eager it is cannot be changed. Each knob is a fixed constant:
  - Resident rows: a channel view keeps its newest 150 rows on a phone and 200 on a desk (`#2427 vibe-talk-windowed-default-on`, `core/settings/residency.ts`). A far-back island is the same size (`core/channels/islands.ts`). The device key `vibe-talk.voice.resident-rows` can override the count by hand, but Settings has no control for it.
  - The step back: the older page is read only when the list is within 80 px of its top (`OLDER_TRIGGER_PX`, `core/channels/paging.ts`).
  - Gap fills: a seam between islands starts filling when it comes within 600 px of the reader's band (`GAP_FILL_MARGIN_PX`, `view/channel/islandview.ts`).
  - Pages: a page is 50 messages (`DISCORD_PAGE_LIMIT`).
- Settings says nothing about loading, so the owner cannot see that loading is incremental. That was the owner's own question: "It IS incremental in both cases right?!"

This is owner-UI fast-track work: a direct owner UI request, P0.

# Design

Name. The feature is "incremental loading". The Settings control is "Message loading", in Settings > Screen and keys, the section that holds the per-device choices (`#457`; Messages holds the synced ones). Its `?` opens a new Help entry, "Message loading". That entry answers the owner's question in plain words: opening a channel reads one page of 50 messages and paints it; older pages are read only as you scroll back; the page keeps a small newest window and lets go of the oldest rows past it, so nothing loads a channel's whole history up front. No user-visible text says "windowed".

One strategy, three parameter sets. A pure module, `core/settings/loading.ts`, maps a choice and the form factor to one profile. It has no DOM and is unit-tested. A choice is a set of numbers for the one strategy. It never selects a second code path.

| Choice | Resident rows, phone / desk | Island rows, phone / desk | Step back starts, px from the top | Gap fill margin, px |
|---|---|---|---|---|
| Lazy | 100 / 100 | 100 / 100 | 80 | 200 |
| Balanced (default) | 150 / 200 | 150 / 200 | 80 | 600 |
| Eager | 300 / 500 | 300 / 500 | 1200 / 1600 | 1200 / 1600 |

- Balanced is exactly today's numbers, so the default changes nothing for anyone. Eager stays well below the 5,000 the owner called too large on 11-27.
- Lazy keeps 100 rows on a phone as well as on a desk. The plan had 75 on a phone, but at 75 the `#2426` islands thrash on a long walk back (a step back, a break-off, the seam filling the middle again; it reproduces with `resident-rows` 75 and Balanced's margins, so it is the islands' own and was reported to the coordinator), and 100 is the smallest budget the residency walk proves.
- Eager's read-ahead distances reuse the old render window's prefetch figures (1,200 px on a phone, 1,600 px on a desk). They are a known scale, not a new guess.
- Page size stays 50 for every choice. The server caps a page, and the search walk's words count pages of 50.

The setting is the device key `vibe-talk.voice.message-loading`, with the values `lazy`, `balanced` and `eager`. Absent or unknown reads as Balanced, and a refused read is Balanced. It is per device, not synced: what a long list costs depends on the device, and a phone and a desk may want different choices. Being per device also keeps the change page-only, with no server key list to edit. A synced choice is a follow-up if the owner asks for one. The hand override `vibe-talk.voice.resident-rows` (when above 0) still wins for the row counts.

Wiring, through existing seams only:

- `residencyBudget` reads the choice for the newest and island rows.
- The step-back check reads its trigger distance from the profile on each check, not from a constant fixed at start. The choice's distance applies only once the reader has left the newest. At the newest the shipped 80 px stands, because residency gives the oldest rows up again there, and a read-ahead at the newest could take back what the next arrival lets go of (a read and trim loop under a small hand-set `resident-rows`).
- The island view takes its gap-fill margin from the profile as a dependency, and the constant stays as the Balanced value.
- A changed choice takes effect at the next read or arrival, without a reload. Moving to a smaller choice lets go of rows only under the residency rules that already stand: the reader is at the newest, no search is open, no pinned row is given up, and the cut falls at a page boundary. No row the reader is reading moves.

Out of scope:

- The internal data-budget module `core/settings/windowed.ts`, and the `dataReachBack` rename and trim, stay with `#2426` R6 (its lane), so the two lanes do not edit the same files.
- The freeze and anchor reports keep their `windowed` field (always false) so the server needs no change. Carrying the loading choice in those reports is a possible follow-up.

# Acceptance Criteria

- Settings > Screen and keys shows "Message loading" with Lazy, Balanced and Eager, set to Balanced on a fresh device. A choice survives a reload. The `?` opens the "Message loading" Help entry, which says that loading is incremental. No user-visible page text contains "windowed".
- Unit: each choice on a phone and on a desk gives exactly the table's numbers. Balanced equals today's constants (`RESIDENT_ROWS_PHONE`/`DESKTOP`, `ISLAND_*`, `OLDER_TRIGGER_PX`, `GAP_FILL_MARGIN_PX`). An absent, unknown or refused value reads Balanced. `resident-rows` above 0 overrides the row counts only.
- Browser, against the residency walk's local fixture server (never the live server), phone 412 and desk 1280: with Message loading at Lazy and no hand override, walk a channel back 300 rows, return to the newest and take one arrival. The held rows are at most Lazy's resident rows (100) plus one page, and the reading row moves at most one whole pixel. The same walk with Eager holds a phone to 300 rows plus one page and gives up nothing on a desk (500 is more than it holds). Every choice's row counts are also held by the unit test of the residency budget.
- Read-ahead, in the page suite: with the list 1,000 px below its top and more history above, Eager has asked for exactly one older page, and Lazy, Balanced and a device that never chose have asked for none. Across Eager's prepend, the row being read moves at most 0.5 px (owner rule 370). At the newest, Eager asks for nothing until the reader leaves it.
- Switching: a new choice is read on the next check, with no reload. Moving to a smaller choice gives up rows only through the residency rules that already stand (after a read or an arrival, at the newest, never a pinned row or an open search's hits), the same path the residency walk's pinned legs exercise.
- A stored `vibe-talk.voice.windowed-lists` key still changes nothing (the existing one-strategy walk stays green).
- Owner-UI screenshot matrix of the control and its Help entry (light and dark, phone and desk, keyboard open and closed), with `BUILD.txt` naming the exact tree. The matrix reaches the coordinator before the owner gate.
- Every gating check counts requests, rows or pixels and waits on conditions. None has a wall-clock budget (owner rule 346).

# Notes

Owner, 2026-11-20, 2:14 PM ET, on being asked whether "windowed lists" was on: "it's off.  Hmm what does that do... ok I'll turn it on.    Without that dose it keep the ENTIRE history right in my browser??  Sounds like we need to test this for a while and move towards it as the default..."

Owner, 2026-11-20, 2:23 PM ET (the request): "Need a better name for this feature than "Windowed Lists"... maybe we can have a setting for how eager/lazy loading is.  It IS incremental in both cases right?!  Because if there are 5000 messages in a channel/thread we don't load ALL of them in the client before showing anything RIGHT?"

Owner, 2026-11-27, 7:39 PM ET (why this is a choice of numbers and not a second strategy): "we're looking for the new smart/incremental loading to become DEFAULT not maintaining multiple strategies.  Also even on desktop I think 5000 messages is too large a target to load.  The loading should be incremental and small."

The answer to the owner's question: yes. Opening a channel reads one page of 50 and paints it, and older pages are read only on scroll-back. Since `#2427` (11-27), the page also lets go of rows past its newest window, so a long session no longer grows without bound.

Unstaffed since 11-20, found by the coordinator's 2026-12-06 owner-UI scorecard. Number reserved by the coordinator. Filed by lane-2862.

Related: #1846 (windowed rendering, superseded), #2426 vibe-talk-sparse-loading-program (the one strategy; R6 owns the data-budget rename), #2427 vibe-talk-windowed-default-on (the residency layer and `resident-rows`).

## Resolution

Delivered by lane-2862 on branch `lane-2862/vt-2862-impl`. The landed commit carries this file as closed.

- Settings > Screen and keys > Message loading (Lazy, Balanced, Eager), with a `?` and a Help entry, "Message loading", which says loading is incremental. The device key is `vibe-talk.voice.message-loading`, never synced.
- `core/settings/loading.ts` holds the table. `residencyBudget` reads the choice. readcore's step back and the island view's fill margin read it through a `loading()` dependency. Balanced is unchanged from before.
- Checks: the profile table and Balanced against the shipped constants (`tests/js/core/residency.test.mjs`); the setting's reader and writer (`tests/js/core/settings.test.mjs`); the control, its words and a refused write (`tests/js/view/settings.test.mjs`); the island margin (`tests/js/view/channel.test.mjs`); the page suite's Settings walk, read-ahead and at-newest cases (`tests/js/page/settings.mjs`, `tests/js/page/scrolling.mjs`); the residency walk's Lazy leg (`tests/residency_browser.py`).
- Unverified until it is live: the full `--all` gate, which runs after the land (owner P0 rule), and the owner's own use of the choice.
