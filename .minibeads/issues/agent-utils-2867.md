---
title: 'vibe-talk-not-loaded-gap-count: the not-loaded gap shows its count and a blank height of min(actual height, one medium message)'
status: open
priority: 0
issue_type: feature
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T14:06:50-05:00
updated_at: 2026-12-06T14:06:50-05:00
---

# Description

The owner (2026-11-30, 3:24 PM ET), verbatim: "Currently I see I still don't have a COUNT in the messages not loaded region I think I would also like some kind of proportional blank space... I dunno if it should be linear or log the height of the skipped messages. But I don't like the messages not loaded gap being so SMALL like a fold/crease. Actually how I'm feeling right now is let's do it as the min of the actual height of what is not loaded (if we have it) and a generous fixed chunk which is the size of a medium sized message." From the same message: "Once a message is on the screen, especially when it was the target of a link or bookmark or back link jump.. IT SHOULD STAY PUT... new stuff can fill in under it."

Where things stand: the count half of this ask landed with the sparse-loading program's layout-count step (#2426): a gap the page could not count itself says "N messages not loaded" (or "N+"), counted from the server copy's layout read, asked once per gap. The height half did not land. The page already tracks each gap's height — measured when it lets rows go, summed when gaps join, shrunk by share when a fill lands — but no renderer draws it: every not-loaded seam stands one line tall, so a gap of three messages and a gap of three thousand look the same, and the seam reads as the small fold/crease the owner rejected. A gap made by a link landing has no height at all yet: it gains a count from the layout read and nothing else. The far search card's seam and the passive seam say "Messages not loaded" with neither count nor height.

This is the height step of #2426's layout work, filed on its own so it ships on the owner-UI fast track. The count must show in every case the page can count; the blank height is the owner's min rule.

# Design

The drawn blank height of a not-loaded gap is `min(actual height, one medium message's height)`:

- The actual height is the summed height of the skipped messages when the page has it: the measured height of rows the page let go of itself, or, for a gap whose rows were never held, the sum of per-message prices from the server copy's layout read (each message priced by the page's existing height-estimator rule from its length, lines and folded flag), asked once per gap and view for seams near the reader, stopping as soon as the sum reaches the cap. At most three layout reads per gap; none per scroll or frame.
- One medium message's height comes from measured row heights — the median height of the rows the page holds at the current width — never a guessed pixel value. A named fallback constant, banded with the page's other tuning values, stands only while nothing has been measured yet.
- A gap whose actual height is not had yet is born at the medium-message chunk, never as a crease, and only shrinks to a smaller actual when pricing lands. The blank is never under one tap target.
- The count words stand centred in the blank, and the whole blank is the tap target that fills the gap from the reader's side. Filling narrows the blank by the arrived rows' share; the seam's height never moves a message that is on screen (the owner's stay-put sentence): growth lands under the row being read, inside the same anchored mutation the count already uses.
- Main inheriting All's gaps re-counts and re-prices them in Main's own order, as the count step already does for counts.
- The same treatment covers every seam that says messages are not loaded: the island gap between two held stretches first, then the far search card's tap-to-grow seam and the passive seam, whose stretches are counted and priced from the same layout read between their neighbouring rows. A seam folded into the seam before it during a filter keeps today's merged look; an "N unmatched messages" line a seam carries keeps its place outside the blank.
- Whole pixels throughout; the seam remains the page's existing seam surface (a line saying how much is not loaded, over blank space), not a card or box standing for a message.

# Acceptance Criteria

- Gaps of known counts (small, medium, and cap-exceeding) on the phone and desktop regimes: the seam's words name the count ("N messages not loaded", "N+" while the server copy may not hold the whole history, "1 message not loaded"), and the seam's height equals `min(actual height, one medium message's height)` within 1 px, the medium height taken from the median measured row height of the same fixture.
- An unpriced gap stands at the chunk height with its count words once counted; pricing a smaller actual shrinks it inside one anchored mutation. Layout reads per gap are counted (at most three) and stay at zero on later scrolls and frames.
- Stay-put: while pricing lands, while a cap-to-actual shrink lands, and while a fill lands above or below, an on-screen message — including a bookmark or link jump target with a tall seam above and below it — moves at most 0.5 px in any frame and 0 px net; arrived rows fill in under the row being read.
- A tap anywhere in the blank fills the gap from the reader's side; after the fill the blank shrinks by the arrived rows' share and the count drops by the arrived count on both sides.
- Switching All to Main over a gap shows Main's own count and blank height for the same stretch.
- The far search card's seam and the passive seam show their stretches' counts and the same min-rule blank; the passive seam remains no control (no tap, no focus), and merged seams during a filter keep the one-seam look with its unmatched-count line in place.
- Every gated assertion is a count (layout reads, rows held, seam heights in whole pixels, pixels moved); no wall-clock assertion and no sleep as synchronization. The new tests fail on the page before this change, where every seam stands one line tall.
- Owner-UI evidence: focused checks of every touched area run (page build, touched page-test slices, touched browser walks), stills on phone and desktop in light and dark with a build record naming the page assets, and an advisory design review of the stills.

# Notes

Owner request 2026-11-30 (3:24 PM ET), quoted in the Description; direct owner UI requests are priority 0 and ship on the focused owner-UI path (focused checks and stills, then the full gate on the landed change). Related: #2426 vibe-talk-sparse-loading-program (the layout route and the count step this completes; its height step is this issue), #2592 vibe-talk-far-jump-reads (the counts-only far-jump walk whose fixture and read counting this extends), #2617 vibe-talk-jump-target-stays-put (the stay-put hold the height changes must keep), #2502 and #2503 (seam merging and the passive seam), #2853 (history islands; holds no seam-height work). The earlier program text said no presentational spacer stands for unloaded messages; the owner's 2026-11-30 ask supersedes that for this seam: the blank is the requested proportional space, sized by the min rule above so it never becomes a screenful of empty scroll.
