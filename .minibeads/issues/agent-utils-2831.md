---
title: 'vibe-talk-summarizer-health-banner-jump: the summarizer health banner shows and hides with no reader hold, so the rows being read jump'
status: closed
priority: 1
issue_type: bug
assignee: mu-sumbanner
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-05T10:16:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

`#summarizer-health-banner` sits in flow above the message list in `#screen-main` (vibe-talk/web/voice.html) and shows or hides with no reader hold, so the rows the reader is on jump. `renderHealthBanner` in vibe-talk/web/src/view/settings/clientconfig.ts is the one place the banner is raised or cleared: from a client-config answer (`applyClientConfig`, `applyPostingIdentity`) and from the live push (`applySummarizerWarning`). It rewrites the banner's chips and full text and sets `hidden` directly. The scroll area below it is the grid's `minmax(0, 1fr)` row, so showing, hiding, or growing the banner (a second standing's chip, the Details row appearing) moves the scroll area's top and shrinks its height, and the line being read moves by that much. A pushed recovery while the reader is mid-list, or typing at the foot, is the visible case.

The banner is part of the #2723 vibe-talk-summaries-agent-cert-named branch, so this work stacks on that branch's tip and lands right after it. Same class as #2830 (the connection banner, the same missing hold) and #2648 vibe-talk-pill-covers-text-keyboard-up: page chrome moving the reader. UI rule R12: never move the row being read.

# Design

- Add `holdingReader(mutate)` to `ClientConfigDependencies` in vibe-talk/web/src/view/settings/clientconfig.ts, the same shape the error panel's owner already takes (`ShellNoticesDependencies.holdingReader` in vibe-talk/web/src/view/shell/notices.ts), and wire the page's `holdingReader` in vibe-talk/web/src/app/main.js `createClientConfig`.
- `renderHealthBanner` computes the short lines, the full lines, and a signature of both. An unchanged signature writes nothing and takes no hold. A banner that is hidden and stays hidden writes its contents with no hold: nothing on screen moves, and holding would snap a reader inside the bottom slack onto the newest line (the `clearError` precedent in notices.ts). Every other render runs inside `deps.holdingReader`: the show path writes the chips and full text, sets `#summarizer-health-full.hidden`, then unhides the banner; the hide path hides the banner before clearing its chips and full text; a visible-to-visible height change rewrites inside the hold.
- `holdingReader` itself stands down at `scrollTop` 0 and off the main screen (vibe-talk/web/src/view/channel/scrollkeep.ts): a reader at the very top is meant to see the header and banner move down. That stand-down is an asserted test case, not an accident.
- The two `createClientConfig` constructions in vibe-talk/tests/js/view/settings.test.mjs gain the new dependency, with an assertion that a show and a hide run inside the hold and an unchanged render takes none.
- Page fixture: `getBoundingClientRect` in vibe-talk/tests/js/page/fixture.mjs pins `#scroll-area`'s top at 0 and its height fixed, so a banner above it cannot move a row in the model and a hold test would pass vacuously. Extend the one shared model #2830 establishes for the banners in flow above the scroll area: the scroll area's top and height shift by the visible banners' outer heights, so both banners' holds are measured against the same layout. Keep the fixture hunks minimal so the second lane to land rebases onto one model.
- Page test in vibe-talk/tests/js/page/rows.mjs beside the existing banner tests, driven by real paths (the live stream's `summaries_health` frames) and the page clock (`page.settle`, timers), never wall-clock verdicts.

# Acceptance Criteria

- Mid-list: a reader parked mid-channel keeps the anchor row within 0.5px across a pushed degradation (banner shows), a pushed recovery (banner hides), and a pushed headline that grows the banner while it stays visible, while the scroll area's own top moves by the banner's height (the witness that the test can see the defect).
- At the foot: a reader on the newest line with the channel composer focused and a draft typed keeps the newest row and the composer within 0.5px across show and hide, with focus and draft kept.
- At the top: with `scrollTop` 0 the banner shows, `scrollTop` stays 0, and the first row moves down by the banner's height.
- No hold when already hidden: a reader inside the bottom slack receiving a pushed recovery while the banner is already hidden keeps the exact `scrollTop`; an unchanged re-push while visible moves nothing.
- The test is RED on the stacked base: with the hold stripped (a `brokenModule` negative control) the anchor moves by the banner's height, and the new test's failure on the unfixed tree is recorded with the evidence.
- Existing banner behaviour stays green: the rows and settings banner tests and the summaries-health browser check.
- Evidence stills of the banner states (phone and desktop, light and dark, keyboard open and closed, Discuss open) on the final sha with BUILD.txt, an advisory design review over the matrix, and a note of what stills cannot prove (the jump itself, covered by the page test's trace). R11, R12, R16, R17.
- Focused suites green on the final sha, then an owner-priority gate on the coordinator's GO; lands after #2723 vibe-talk-summaries-agent-cert-named (rebased onto its new tip if it moves, or onto main once it lands).

# Notes

Owner-UI fast track, P1 (the liaison, 2026-12-05). Stacked on #2723 vibe-talk-summaries-agent-cert-named at 4e5a0229e; the banner under repair is that branch's. Related: #2722 vibe-talk-summaries-health-live-push (the push that drives the banner), #2830 (the connection banner's missing hold; the fixture model is shared with it), #2648 vibe-talk-pill-covers-text-keyboard-up and #33 error-banner-scroll-shift (the same class; the error panel's hold is the pattern). Staffed 2026-12-05 with mu-sumbanner.

Resolution (2026-12-09 close pass): `6fba1d0649`, `60e5c67ca5` — the reader is held across the summarizer health banner showing, hiding and resizing. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
