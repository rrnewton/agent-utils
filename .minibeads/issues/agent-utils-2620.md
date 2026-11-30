---
title: 'vibe-talk-second-link-never-lands: a second link to a message newer than the island the first link left never lands; the page walks older pages and says Older than what is loaded'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-30T16:16:00-05:00
updated_at: 2026-11-30T16:16:00-05:00
---

# Description

The minimal steps, on the real router (`tests/islands_server_browser.py`'s fixture: the release binary with `--fake-discord`, 1,200 seeded top-level messages, the whole history held), in a fresh browser profile at 1280x800, with no reload:
1. Open a link to message 400 (`?c=<channel>&v=main&m=discord:<channel>:<id>`). It lands: an island of 51 rows, and "Here is the linked message."
2. Open a link to message 800, newer than that island. Its row never lands. The status says "Older than what is loaded.", the URL drops to `?c=<channel>&v=all` without `m=`, and the first island's 51 rows stay standing.

A first link always lands, in a fresh profile, by R3's id-based landing. An OLDER second link lands too (400, then 200).

Seen by cl-loading on 2026-11-30 while building `#2426` R5b's count walk, with a scratch probe: `islands_server_browser.Server`, one server, one fresh persistent browser profile per sequence, each link's row, URL and status line read after it. Results per page build:

| Sequence | main 784e9da56 | 947f74e54 (before R4's #2504/#2503) |
|---|---|---|
| 400 then 200 (older), v=main | lands | lands |
| 400 then 800 (newer), v=main | NEVER LANDS: "Older than what is loaded." | NEVER LANDS: the same |
| 200 alone, v=main | lands | lands |
| 400 then 200, links asking v=all | never lands: "Further back than 5 pages — scroll up." (301 rows) | lands |
| 400 then 600 (newer), v=main | never lands: "Older than what is loaded." | lands |

The second row fails on both builds, so the bug predates R4 and `#2503`. The fourth and fifth rows differ between the builds, but each ran once, so whether either is a regression (rather than timing) is NOT YET SHOWN.

Every link URL ends at `v=all` whatever it asked: a link opens All, by design. That part is not the bug.

# Design

The suspected path: the second link does not take R3's id-based landing (one `around` read, `placeStretch`, the target pinned). It takes the reply-jump walk in `web/src/view/channel/replyarrows.ts` (around lines 720-770), which looks for the target by stepping OLDER, at most `REPLY_JUMP_PAGES` pages, and then gives up:
- after 0 pages walked: "Older than what is loaded.";
- after N pages: "Further back than N pages — scroll up.".

A target NEWER than the held island can never be found by walking older pages. So the link router chooses the reply-jump walk once the channel already holds rows (an island), where it should land by id as R3 does on a cold open.

The fix: a link (or any jump by id to a message not held) always lands by the id-based around read, whatever the view holds; the reply-jump walk stays only for what it was for, if anything still needs it.

## Design notes

Added by mu-jumpstay's Step 0 (2026-11-30), from the landing code: in `seekMessage` the around landing is tried only where no older step is in flight (`if (deps.jumpAround && !deps.olderPages().inFlight)`), and `jumpAroundFrom` reports a landing only where the placed stretch reaches the rows the view already holds (`placeStretch` in `vibe-talk/web/src/core/channels/islands.ts` has a below-held, gap and overlapping case, but no case for a stretch that stands disconnected on the newer side). Either gate leaves a newer target to the older-only walk below. The fix is pinned by counting around reads in the walk: the newer leg must take exactly one.

The landing itself goes through the one shared target-landing entry point filed under `#2617` (owner rule, 2026-11-30: one path places a target and arms its stay-put hold, never N copies), so a target landed this way also stays put.

# Acceptance Criteria

- In one profile, with no reload: a link to 400, then 800 (newer), then 600 (between), then 200 (older). Each lands its row with one timeline request (around its id), and the target's top moves at most 0.5 px across its fill (rule 370).
- The same with links asking v=all.
- A walk checks these on the real router and fails on main.
- No status line says "Older than what is loaded." for a message the server's copy holds.

# Notes

Number allocated by coordb on 2026-11-30. Filed by cl-loading, issue file only.

The fix goes to mu-jumpstay, alongside `#2617`: it is the same jump and landing code, so one lane avoids a race. It lands as its own commit. `#2426` R5b's count walk avoids second links (each failure leg opens a fresh profile) so as not to depend on it.

Related: `#2617` (a jump target that must stay put), `#2426` (R3 links always land; R5b), `#1911`/`#1886` (the reply-jump walk's stall handling).
