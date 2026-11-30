---
title: 'filter-walk-past-far-cards: a filter change while far search cards stand walks back through the plain older step, drawing that page above every far card and losing the hits it loaded'
status: closed
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T06:59:00-05:00
updated_at: 2026-11-29T08:02:00-05:00
---

# Description

While a search stands, hits older than everything the channel view holds are drawn as far cards (`#2426` R4) in time order, each with its seam. A filter change keeps the reader's place (`#243 filter-keeps-selection`, filterplace.ts `keepingFilterPlace`). When the row it keeps is hidden by the new filter and is older than everything loaded, it walks back older pages to reach it (`walkToFilterAnchor` -> `loadOlder`).

With far cards standing, that walk goes wrong.
- It reads the plain older page below the oldest held row, and that page is drawn at the list's head (`loadOlderTimeline` -> `applyTimelinePage`), ABOVE every far card, out of time order.
- A search otherwise never takes this step: `maybeLoadOlder` returns while `searchOffered()`. Only the filter walk calls `loadOlder` directly.
- Then the next filter change re-places the cards. The hits that page loaded are held now, so their cards go, but some of them are drawn nowhere: no card and no row.

Found 2026-11-29 by cl-loading while building `#2551`'s walk step. The fixture is R4's walk (`search_hits_islands_browser.py`, author scene): desk 1280x800, words "kestrel", the author filter on Mine.
1. Far card 760 was grown into an island (750-770).
2. The island's gap seam was tapped twice (`#2551`: island seams stand in a search, and a fill runs the search pass). That brought 771-870.
3. The scroll keeper's row was far card 720, one of the owner's, older than the island. The reader pressed Theirs, which hides 720.
   - The stack, recorded in the page when the older read was asked: `setAuthorFilter` -> `keepingFilterPlace` -> `placeFilterAnchor` -> `walkToFilterAnchor` -> `loadOlder` -> `loadOlderTimeline` -> `readTimeline`, with `before=c:550&reason=older`.
   - That read brought ids 700-749. Rows 701-749 were drawn at the very top of the list, above far cards 300, 340 ... 740. Cards 700 and 740 still stood, while their messages were in that page.
4. The reader pressed Everyone. Cards 300-680 now stood above rows 701-760, and 720 was a shown row.
   - Hits 700 and 740 were drawn nowhere: no card, no row, though both say the word and both are held.
   - The walk's check: "desk-1280: Everyone: 41 far cards stand, not 44 (extra [], missing ['700', '720', '740'])". 720 is "missing" only as a card; it stands as a row.

Logs in cl-loading's scratch (r4c/p2551/):
- `dev/walk-full.log`: the failing run;
- `probe/olderstack-desk2.log`: the stack;
- `probe/everyone-desk2.log`: what stood after each step;
- `probe/nofill-*.log` and `probe/theirs-main-*.log`: the tries without a fill.

Tries without the two fills, so far none reproduced it:
- `#2502`'s page (26a0ad5b), the same scene with the fills replaced by putting the reader where they leave them: 2 tries.
- `#2551`'s page, the same: 1 try.
- main's page (e860b782): no growth, no fill, the reader's first row one of the owner's far cards (720), then Theirs and Everyone, desk and phone. No older read was asked, and all 50 cards stood after.

So the walk needs a kept row, a far card the new filter hides, and nothing it can stand on instead (`anchor.alternate`, the filter hold's kept row, hidden too). The fills set that up: the hold's kept row became a row they loaded, which Theirs also hides. Whether a reader reaches it on main is not shown yet; the cause is not in `#2551`'s code.

# Design

While far cards stand, the filter walk does not read through the plain older step. A far card is in the list already: the reader is placed on the far card standing for the kept message, or on the nearest card or row the new filter shows, as `placeFilterAnchor`'s substitute does.
- Its page is never drawn above the cards.
- No hit loses both its card and its row.

If a walk is still wanted under far cards (a kept message that is neither held nor a card), it reads by `around`, the way islands do (R2's `placeStretch`), never by the plain older page.

# Acceptance Criteria

- After `#2551`'s fills under Mine, Theirs and then Everyone keep every far card the filter passes standing, or its row drawn where its card stood, and the list stays in time order: no row above an older far card.
- No older page is read by the filter walk while far cards stand.
- A walk checks the sequence above on phone, desk and desk2, and it fails on today's page (the `#2551` head before this fix).
- The reader's row holds within 0.5 px through each filter change (rule 370), as `#243` promises.

# Notes

Filed by cl-loading at coordb's request, 2026-11-29 ~7:00 AM ET. The number is coordb's, and the liaison ranks it (owner-visible: rows out of order, found messages vanishing).

`#2551`'s walk runs its fills after the filter steps until this lands, and names this issue.

Reachability, measured by cl-loading 2026-11-29, 7:00-8:00 AM ET (liaison 1260; load1 124-241; probe `p2551/probe/reach2557.py` and a copy of the walk with its fills before the filter steps, logs in `p2551/probe/batch*/`):
- On main's page (vibe-talk as at e860b782), not reproduced: 0 of 9.
  - 7 runs with a fill landing during the search, the only way one lands there: the reader reaches an island's seam with no search standing (its fill is asked), then types the words and chooses Mine, then the read answers; 4 on desk, 3 on phone.
  - 2 runs with no growth or fill, the reader's top row one of the owner's far cards, on desk and phone.
  - The late fill itself is `#2551`'s live bug: 7 of 7 showed all 50 of its rows unfiltered under Mine. That is fixed separately as `#2551`'s part a.
- On `#2551`'s page (island seams stand in a search, fills tapped in it):
  - The walk's author sequence (grow under Mine, press a seam-carried line, two island fills, Theirs, Everyone): desk 8 of 8, each "Everyone: 41 far cards stand, not 44 (missing ['700', '720', '740'])" with the `before=c:550` read on Theirs; phone 0 of 4.
  - The same fills without the line press: desk 0 of 4, phone 0 of 3.
  - The late fill as on main: desk 0 of 3, phone 0 of 3.
- So `#2551`'s in-search fills make this reachable (with the reader state the line press leaves), and main has not shown it. Liaison 1261: `#2551`'s part b (seams standing in a search) waits for this fix. Its part a (the late fill lands filtered, seams still hidden in a search) does not.
- Owner: a fresh lane, mu-filterwalk (liaison 1261), based on main. It reads these logs in cl-loading's scratch, `r4c/p2551/`.

Related: `#2551`, `#2502`, `#2426` (R2, R4), `#243`, `#262`.

## Resolution

Landed on main as 4a57030f0 (four commits on dbad6fad, gated head 693c7e133), and live: deployed 2026-11-29 at 6:17 PM ET as 033d879f, bundled with `#2552`, with a clean watch.

While a far search card stands, the filter walk never reads the plain older page: `placeFilterAnchor` and `walkToFilterAnchor` in filterplace.ts now require that no far card stands before walking, with `farCardsStanding` wired in main.js from the placed hits in the visible list. The reader falls through to the existing substitute — the far card standing for the kept message, or the nearest shown card or row. No around read was needed: every kept message in the failing sequence is held, a standing card, or has a shown neighbour.

The acceptance criteria:
- The new filterwalk scene (grow under Mine, two island fills, Theirs, Everyone) asserts no plain older read, time order, and a card or a row for every hit: passes on phone, desk and desk2, including after the `#2551a` rebase whose fills run the filtered search pass.
- The unit test for the guard fails on the pre-fix tree for the exact reason (the plain older read is called) and passes with the fix; the node suite passes whole (3551).
- The full R4 walk, `#2545`'s walks, the overlay and boot_guard walks, scripts-check and typecheck pass; the owner gate on 693c7e133 was green with failed and incomplete empty.
- Stills of the list after Everyone (light and dark, phone, desk and desk2) were approved by the liaison.

Waived for this change by the liaison: keyboard-open and Discuss-open still cells (a placement fix; no new surface and no composer touched). Design review finding F2 (the Threads scope pill checked at phone/desk but not desk2) is pre-existing on main's page, shown by a desk/desk2 pair of stills from the unfixed tree; no issue filed, at the liaison's direction.
