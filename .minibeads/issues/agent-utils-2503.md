---
title: 'far-card-not-islandable-no-seam: far search cards that cannot be islands get no seam and stand directly on the held rows'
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

R4 claims (a): "a far card never stands on the held rows as if the stretch between were loaded". Since the fix for R4 review f1ec's finding 4 (`olderwalks.ts`, the islandable test), two kinds of far card take no seam at all:
- a far thread reply in Main with "in threads" turned on (off by default in Main);
- any far card on a provider without threads.

Such a card stands directly on the held rows. A far reply that is the newest far card sits directly on the newest window, as if the stretch between were loaded. The old seams did nothing when tapped, so removing them was defensible, but the claim now holds only for cards that can be islands.

# Design

- Give far cards that cannot be islands a passive seam: "Messages not loaded", with no grow button.
- Or record the exception in `#2426`'s R4 requirement.
- The liaison decides which.

# Acceptance Criteria

- No far card stands directly on a held row. A walk checks it for a far thread reply with "in threads" on, and for a provider without threads.
- If the decision is to record the exception instead, `#2426` names it and the walk asserts the exception exactly.

# Notes

Numbered by coordb on 2026-11-28 in the GO message for R4's owner gate on 7bb83be0 (`#2426` R4, head 4), from the follow-ups listed in R4's evidence README. Filed 2026-11-29 by cl-loading (issue file only); the numbers were given out by message and had no file until now. It is R4's review f1ec, N3 (LOW; confirmed by reading).

Related: `#2426` (R4).

## Resolution

Fixed on main as 472565284. It landed with `#2504` (61709a2ff) from one owner gate on 239ca43c2: pass, 251 steps, nothing failed, incomplete or known-red, reload_place included. Live since 10:12 AM ET on 11-30 (release 47256528), with the 15-minute watch. The liaison chose the passive seam (option A, 1324), set its words (1325) and passed it (1329).

What changed (olderwalks.ts, 12-channel-rows.css):
- Every far card now gets a seam. A card that can be an island keeps its tappable seam; any other card gets a passive seam in the same place, which goes with its hit. The two kinds of card that cannot be islands:
  - a far thread reply in Main with "in threads" on;
  - every far card on a chat service without threads.
- The passive seam is not a control. It is plain words on a muted line: a dotted rule, smaller words, no target size, no pointer, press or focus look, no button, no role.
- Its words are chosen each time the list or the step back is drawn:
  - While the step back offers to search further back: "Older messages not loaded · “Search before” at the top loads them" (phone, 480 px and under: "Not loaded · …"). The name is read from the step back's own label source (`stepBackName`).
  - While it does not (a walk further back is under way): "Older messages not loaded · close the search to load them".
- On a chat service without threads, the view keeps no timeline rows, so the oldest held row is read from the list itself (`oldestLoadedMs`, never a far card).
- A walk further back re-places the far cards after each step (`placeHitsForWalk`, the placement alone). So a far reply's passive seam goes once the walk loads the stretch around it.

The acceptance criteria (3 of 3 runs on the gated page for every scene, and the post-deploy guard):
- `threads-reply` (phone, desk, desk2): 50 far cards and 50 seams, 1 of them passive (under the far reply 9500), none a control, none on a held row.
- `no-threads` (phone and desk; desk2 opens it in one column): 50 cards and 50 seams, all 50 passive.
- A tap on a passive seam moves its card 0.00 px and asks nothing. The seam takes no focus, has no role, and its tabIndex is below 0.
- Both word directions are asserted.
- After the walk, no passive seam says "not loaded" over what the walk loaded.
- Negatives, each failing on its own line:
  - main's page: "desk-1280: 49 seams stand among the 50 far cards (R4: one each)" and "desk-1280 no-threads: 0 seams stand among the far cards, not 50";
  - without the walk-step re-placement: "passive seams still say not loaded under cards ['9500'] inside what is loaded";
  - without the no-threads fallback: "0 seams stand among the far cards, not 50";
  - without the per-render wording: "with the step back saying 'Fetching older messages… · Stop', the passive seams say ['Older messages not loaded · “Search before” at the top loads them'], not 'Older messages not loaded · close the search to load them'".
- Owner-UI matrix: 64 stills, light and dark, phone, desk and desk2, before and after. They include the passive seam beside a tappable one (reply-desk) and the fallback words (reply-*-fallback).
- Contrast (liaison 1329), computed colour over the page background: the words measure 5.41:1 in light and 6.97:1 in dark, above the 4.5:1 small text needs. They use the tappable seam's colour.

A slip on the way, caught before the gate: the first fix re-ran the whole server render on each walk step. That stopped the step back's count advancing on a second press, and two_column's search-advance went red. The landed fix re-places the cards alone, and two_column passes.

Post-deploy guard, LOCAL, fixtures only (shared with `#2504`):
- The page was built from an export of 472565284. Its fingerprint is 3dbb75dc909f52bc, the gated page's, and the change's 4 files are the gated blobs.
- The deployed binary (release 47256528), copied to scratch, carries the passive seam's class (53 times) and both of its wordings.
- All rc 0, from 10:17 to 10:26 AM ET on 11-30:
  - the R4 walk (refine, threads-reply and no-threads on every profile, with the counts and words above), two_column, search_scroll, search_hits_pinned, server_hits, filter_walk_note, search_date_filter, search_unmatched and search_gap_press;
  - islands_server and reload_place, both on the deployed binary.
- The walk's log also holds 4 "connection reset by peer" traces from the local fake server: the browser drops idle connections as a test context closes. The gated runs hold the same (6, 6 and 4).

Unverified:
- Screen-reader words: the seam is plain text in an li (no role, no aria-label). Not tried with a real screen reader.
- Widths under 412 px, and whole-pixel placement of the line (R11): not measured.
- Real devices: not run.
- The line is a sentence hint, a tension with R5 that the liaison accepted when setting its words.
