---
title: 'search-tall-card-phone-author-top-edge: the R4 walk grows a far card standing across the list top edge on the phone with Mine, using a card tall enough to pass under the chip panel'
status: closed
priority: 2
issue_type: task
assignee: cl-loading
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T13:57:00-05:00
updated_at: 2026-11-29T22:35:00-05:00
closed_at: 2026-11-29T22:35:00-05:00
---

# Description

`#2507` made the R4 walk (`vibe-talk/tests/search_hits_islands_browser.py`, `#2426`) grow a far search card standing across the list's top edge, and assert that the grown hit holds within 0.5 px and that the card is the scroll keeper's anchor at the tap. It does this in the links scene and in the author scene (Mine).

One case is not covered: the phone with Mine.
- At 412x915 by touch, the search bar floats over the list. With Mine chosen, its chip panel reaches about 204 px down.
- So no far card of the fixture's height can stand across the list's top edge with its seam in view: the seam is under the panel.
- For that case the scene grows a far card whose seam is in view instead (liaison 1237). It keeps the keeper-anchor check only for the top-edge cases.
- So, on the phone with Mine, a growth across the top edge, the case where `#2507`'s bug moved the list, is not walked.

# Design

- Give the author scene a far card tall enough that it can stand across the list's top edge while its own seam is below the chip panel and on screen. That means a long message among the owner's far hits in the fixture, taller than the panel's reach plus the seam.
- On the phone with Mine, grow that card at the top edge through `#2538`'s coordinate tap, as the desk profiles do. Assert what the links and author scenes assert there: the grown hit holds its card's top within 0.5 px (rule 370), and the card is the scroll keeper's anchor at the tap.
- It may fold into `#2502`'s walk work (the same walk and fixture), so it waits for `#2502`.

# Acceptance Criteria

- On the phone with Mine, the R4 walk grows a far card that stands across the list's top edge with its seam in view below the chip panel. It asserts the hit holds within 0.5 px and that the card is the keeper's anchor at the tap.
- The scene fails on a page with `#2507`'s top-edge bug: the scroll keeper re-finding a hidden row by id and measuring its zero box.
- The desk and desk2 profiles and the links scene keep their checks unchanged.

# Notes

Filed by cl-loading at coordb's request, 2026-11-29 ~2:00 PM ET. The number was reserved by coordb on 2026-11-28 in `#2507`'s follow-ups and named in `#2502`'s notes. Its issue file was never written, the dropped-draft pattern; this files it. It waits for `#2502`, and may fold into its walk work.

Related: `#2507`, `#2502`, `#2426` (R4), `#2538`.

## Resolution

Landed on main as 4909f055 (tests only, so no deploy; it rides the next one), replayed from the gated 479e01fd (gate: pass, 249 steps, no failed, incomplete or known-red step). coordb approved the design (liaison 1316 for the evidence).

One change from the Design above: a long message does not make a tall card. Every message, far cards included, folds to three lines of prose ("(~N more words)"), so a far card stands about 125 px however long it is. A fold draws a table whole (present/rows/fold.ts), so the fixture gives two neighbouring far hits a line and an 8-row table, in `content_html` as the server renders it, with the markdown in `content`. Their cards stand about 340 px tall on the phone. 600 is the owner's (Mine passes it); 580 is not.

The acceptance criteria:
- The phone with Mine. The author scene now always takes the top-edge case. It picks the tall card the filter would hide where one stands, else the one it passes (the walk's one rule). It puts that card in the screen's middle, then across the list's top edge with its seam below the chip panel. Then it asserts what the other sizes assert: the card is the scroll keeper's anchor at the tap, and the grown hit holds within 0.5 px. In three walks on main f4b1f7c5's page, and once on main 27f436e3's page, the tall card 800 grew at the top edge and its hit moved 0.16 px each time.
- The negative. On today's page with `#2507`'s page fix (f46c9b87) reverted, the card Mine hides (780) still stands. Its growth at the top edge moved the row below it 541.48 px, and the walk fails at the rule-370 check. A control with the tables taken out fails on the phone at placing the card: its seam stands under the chip panel (card -4..121, seam 133..177, panel foot 204).
- Desk, desk2 and links keep their checks, all passing: growths 0.03 px, the press of a seam-carried line 0.00 px, 10 clears within 0.00 px, worst move 0.44 px. On the reverted page, desk's author growth held (0.03 px) and the walk failed at the next check, the bucket chip's count ("50 in main"), `#2507`'s filter rule.

The evidence, in cl-loading's scratch, r4c/p2548/:
- probe_tall.py and probe-phone-rows8.png: the measurement before any code;
- ev/ and ev-summary.txt: scripts-check, the tests/js glob 3565 of 3565, the walk three times at load1 171-199, the negatives and the control;
- ev-main27f4/: the second-lander walk;
- shots/: the -edge-grown stills, which the walk now keeps with --screenshots;
- neg-src/ and web-neg2507/: the negative page.
