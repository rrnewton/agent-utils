---
title: 'filter-walk-past-far-cards: a filter change while far search cards stand walks back through the plain older step, drawing that page above every far card and losing the hits it loaded'
status: open
priority: 1
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T06:59:00-05:00
updated_at: 2026-11-29T06:59:00-05:00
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

Related: `#2551`, `#2502`, `#2426` (R2, R4), `#243`, `#262`.
