---
title: 'vibe-talk-jump-target-stays-put: a bookmark, link or back-link jump target moves when rows load above or below it'
status: closed
priority: 1
issue_type: bug
assignee: mu-jumpstay
labels:
- vibe-talk
created_at: 2026-11-30T17:58:00-05:00
updated_at: 2026-12-04T07:32:00-05:00
closed_at: 2026-12-04T07:32:00-05:00
---

# Description

Owner report, 2026-11-30 at 3:24 PM ET: following a bookmark back to a top-level message with a thread landed on the message, with a "Messages not loaded" seam under it. The messages under it then started loading and the screen jumped, so the target left the place the jump put it; the owner followed the bookmark again to get back.

Standing rule (owner rule 370, ui-rules R12): once a message is on screen, especially when it was the target of a link, bookmark or back-link jump, it stays put. New content fills in under the row being read, never through it. The measured bar is at most 0.5 px of movement per frame, during and after the jump, while rows load above or below the target.

Step 0 findings (mu-jumpstay, 2026-11-30, local sources only):

- No page trace exists for 2026-11-30 in the owner's trace folder: the newest traces there are from 2026-11-27. The movement magnitude for the owner's own jump is therefore unmeasured; the liaison may ask the owner to save one.
- The server log window 20:15-20:24Z shows no `around` or `grow` read for the bookmark follow, and no seam-fill read naming the target; the only older-side reads are at 20:21 (served `cache-around`/`cache-older`). The loss is a client-side placement loss, not a server read moving the row.
- A link landing arms the stay-put hold and a bookmark landing does not. `landOnDeepLink` (`vibe-talk/web/src/view/shell/navigation.ts`) calls `noteJumpAnchor` after `revealRow`, so the jump anchor (`vibe-talk/web/src/view/channel/jumpanchor.ts`) is asked first by the scroll keeper's capture and re-placed by the list keepers on every size report. `landOnBookmark` (`vibe-talk/web/src/view/channel/bookmark.ts`) only nudges the list once, expands the row and selects it: it never notes the jump anchor and never re-asserts. After a bookmark landing the scroll keeper therefore falls back to the first row on screen, not the target.
- The loads that then move it are the seam fills. A seam within reach fills on scroll (`vibe-talk/web/src/view/channel/islandview.ts`: `onScroll`, `fill`), landing its rows inside one `preservingScroll` mutation and then running a break-off that can redraw again. Each single mutation holds whatever its capture picked; with no jump anchor armed there is no per-frame correction afterwards, so any height change above the target (a fill above, a redraw, a row above settling) moves the target by that height, once and visibly.

Related but separate: `#2620 vibe-talk-second-link-never-lands`. A second link to a message newer than what is held never lands at all. That is a landing failure in the seek walk, not a stay-put failure after a landing; the owner's re-follow did get back, so it does not by itself explain the 3:24 PM jump, though it can compound a re-follow whose target is newer than the island the first jump left held.

# Design

One shared entry point places a jump target and arms its stay-put hold (owner rule, 2026-11-30: no N redundant paths). Working name `landOnTarget(row, id, place)` in a new `vibe-talk/web/src/view/channel/targetlanding.ts`: it expands the row, places it through the caller's one placement, then notes the jump anchor; no caller arms the hold itself. The link landing (`landOnDeepLink`), the bookmark landing (`landOnBookmark`), the back-link and reply-arrow landings, the reply-count landing and the search-hit landing all call it; `#2620`'s around landing routes through it too. A static test fails if the jump anchor is armed (`noteJumpAnchor`) anywhere outside that module. Step 0 inventory: only the link landing arms the hold today; the bookmark, reply-arrow and reply-count landings place without it (copies to fold); the found-message hold (`#2423`, the filter place's hold) and the gather's `keepOnScreen` nudge are different mechanisms (a filter-change hold, and a one-shot nudge keeping a bystander row put across a gather) and stay separate, with the reason stated in the handoff. If a fold proves too big for this fast track, the bookmark-through-the-shared-path change lands now and the rest is filed as one follow-up.

Arm the same stay-put hold for every jump landing, bookmark included, and keep it while rows load above or below the target:

- `landOnBookmark` lands through the shared entry point, so the scroll keeper's capture asks for the target first and the list keepers re-place it on size reports, within 0.5 px per frame.
- Seam fills, break-offs and redraws landing during or after the jump keep holding that anchor; growth extends below the row being read. No change to the seam's look or height (a concurrent lane owns the seam's count and capped height; any shared-file change is stacked through the coordinator, not raced).
- The hold lets go exactly as the existing jump anchor does: the reader scrolls, the list context changes, or the next jump lands.

Evidence is local fixtures only, never the live page.

# Acceptance Criteria

- A fixture walk: a bookmark jump onto a row with a "Messages not loaded" seam, with loads landing above and below during and after the jump; the target moves at most 0.5 px on every frame, on phone, desk and desk2 viewports, with event or condition waits only.
- Negatives on the pre-fix page fail with the observed jump: a no-op negative and a wrong-result negative.
- The screenshot matrix (light and dark, phone and desktop, keyboard open and closed, Discuss open), a build record with the tree and bundle fingerprint, and a fresh advisory design review of the stills.
- The R4 walk, islands, link island, reload-place and scroll-stability suites stay green, and all `tests/js` pass.

# Notes

Number allocated by coordb on 2026-11-30; owner fast-track. Filed by mu-jumpstay, issue file only.

Related: `#2620 vibe-talk-second-link-never-lands` (separate landing failure), `#2654 vibe-talk-search-hit-landing-shared-path` (the one remaining landing path outside `landOnTarget`), `#2423` (the found-message hold), `#2426` R3/R4 (link landings and passive seams), `#2503`/`#2504` (passive seam growth), ui-rules R12.

## Resolution

Landed on main as 01d39782c (range efc49d9be..01d39782c, 15 files), released deployed 2026-12-04 (01d39782 live; liaison-led live check after the owner reloads).

The fix: one shared entry point `createTargetLanding({expand, note}).landOnTarget(row, id, place)` in `vibe-talk/web/src/view/channel/targetlanding.ts` — expanded, placed, armed; link (incl. the landed bubble), bookmark, back-link and reply landings all go through it so the jumped-to (or bookmarked) row holds its screen spot. The height keeper in `listkeepers.ts` now also observes `#discord-log` itself, which is what stops the target moving when a row settles above or below it while messages arrive.

Gate e1066891: 267 steps, CLEAN (pass, exit 0, failed/incomplete/known-red empty) on 37c0b5a1d, superseding the earlier green-gated-but-unlanded 69d6ad610 audit on 4a1a68a53 (that sha's audits were red only on test bookkeeping; the landing itself never changed one byte of product code).

The discriminating measure is in `vibe-talk/tests/bookmark_jumpstay_browser.py --web-root` on the main page: a row above the jump target settles 120 px taller after the jump, and the target's painted top moves 119.7 px on the pre-fix page and at most 0.06 px on the fixed page (measured on a ResizeObserver pass over `#discord-log`, so it is the painted row, not a pre-correction read). The seam-fill, foot-clamped-fill and live-arrival legs pass on both pages at <= 0.5 px per frame and are locks, not the discriminator. Rule 370/ui R12: the row being read holds its place; growth extends downward from the read position.

What screenshots could not decide (R17): the stills prove the bookmarked row is at the right place at rest; they say nothing about staying there under load — that proof is the walk. The remaining gap is `#2654`, where the filter's found hold becomes a `landOnTarget` option rather than a second hold.

Owner's real page load, verified by the liaison from the server log on 2026-12-04: at 12:25:23Z the owner's client took `GET /` 200 with js `voice.7cfe3b1e` (the 01d39782 build), after the liaison's 6:49 AM summary, then a signed-in client-config, with 0 errors since. The heights and the stay-put hold were verified on the live page.
