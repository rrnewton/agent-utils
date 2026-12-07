---
title: 'vibe-talk-draft-jump-pushes-back: tapping Draft jumps to another thread with no way back; the jump pushes a back entry like a link jump'
status: closed
priority: 1
issue_type: bug
assignee: mu-draftback
labels:
- vibe-talk
- ui
created_at: 2026-12-05T02:47:00-05:00
updated_at: 2026-12-07T21:17:49-05:00
---

# Description

Owner report (2026-12-05, 2:40 AM ET), on Android: "when I click the draft button it can [jump] to some totally different thread but it doesn't leave a back [mark] so I can't get back where I was. It should [work] just like following other links to linked messages."

Today's behaviour, named so it is replaced and not drifted from. The Draft chip (`#819 voice-page-quoted-reply-and-draft-chip`, `#846 draft-chip-honest`) is pressed in `pressDraftChip` (`vibe-talk/web/src/view/channel/replysession.ts:540`), which calls `openDraft` (`:464`). Only one of its sub-paths takes the link jump: a reply or quick-reply draft whose message row is not drawn is jumped to with `jumpToMessageLink({channel, message, thread: null})` (`:489`), which discards the message's thread, and the row is then re-placed by `intoView(row, "center")` (`:498`) outside the one target landing (`#2617`). The other sub-paths record no return spot at all: a composer draft in another thread is reached by `openThread` / `closeThread` (`:475`, `:478`; `vibe-talk/web/src/view/channel/threadlist.ts:858`), which swaps the thread level for a thread level, so the back stack only replaces its top entry (`vibe-talk/web/src/core/navigation/backstack.ts:248`) and Back leaves that thread for its origin view, never the thread, message and scroll position the reader came from; a reply or quick-reply draft whose row is drawn is scrolled to with `intoView` (`:498`) and opened, so Back at most puts the reply box down and leaves the reader on the draft's message. A link to a linked message behaves differently by design: `jumpToMessageLink` (`vibe-talk/web/src/view/shell/navigation.ts:1613`) records the reader's spot (place, column, anchor message, height, focus), takes the jump as a back level (`:1720`), lands through `landOnTarget` (`:1124`), and Back returns to that spot (`returnToLinkSpot`, `:1834`). The Draft jump must do the same.

# Design

- Every move the Draft chip makes goes through the existing link-jump path; no second history mechanism and no second landing hold. Reply and quick-reply drafts jump with the message's full link reference (its thread included, a root naming none, as `deepLinkRefOf` builds it), whether or not its row is already drawn — a landing in place still takes its jump level, as `#2273` established for held messages — and the `intoView` re-placement is removed: the row is expanded, placed and held solely by `landOnTarget` (`vibe-talk/web/src/view/channel/targetlanding.ts:32`), and the reply box grows below the held row (ui-rules R12). A composer draft in a thread jumps to that thread's root message and then focuses the composer; a main-channel composer draft takes a place-only jump through the same jump record (one thin entry beside `jumpToMessageInPlace` / `jumpToMessageInView`, `navigation.ts:1625`), arriving at the main place with no message landing.
- The jump's outcome gates what opens: if Back ends the jump while it still walks, nothing opens or focuses over the restored spot. A draft whose message cannot be landed keeps the jump's landed-or-reason behaviour (`#2080`) and its words; no draft is lost, emptied or sent by any of this.
- Back returns as it does from a link jump: Android back and browser back walk the same entries, and the thread's in-page back arrow returns to the spot in one tap when the thread on screen is the jump's (through the top-level close path `#1082` uses for its reader Back button, `documentBack` at `navigation.ts:756`); with no jump standing the arrow keeps today's leave-thread behaviour. Press counts follow the levels: a reply open over the jump is put down by the first Back (draft kept, reader stays on the draft's message) and the jump is undone by the second; a composer jump returns on the first Back. Chained Draft taps stack jumps as chained links do, Back walking back one draft at a time.
- Coordination: `#2623 vibe-talk-autoplay-back-to-previous-message` shares only the landing hold (its finished-row placement moves nothing; this landing centres and lets the reply box grow below the held row) and touches no file here. `#2630 vibe-talk-reply-to-back-arrow` draws the reply-to arrow and lands through the same `landOnTarget`; its way back is the same-context chip, and that jump taking no history entry is unchanged — the owner asked Draft to work like a link, which is the jump chain. `#2654 vibe-talk-search-hit-landing-shared-path` owns the `landOnTarget` options change; this change adds no option and no second hold, so either order lands cleanly. UI rules R5 (the chip as it is), R12, R15 (existing surfaces only), R16 and R17 govern; no new chrome.

# Acceptance Criteria

- Page tests (red on main first, each with a negative control that removes the jump's return): a reply draft in another thread — Draft opens that thread with the reply focused on its draft words under one jump entry, Back puts the reply down with the draft kept, Back again restores the starting view, message and height; a composer draft in thread B from thread A — Draft focuses B's composer under a jump entry, Back restores thread A on its message at its height (on main the entry never changes and Back lands on B's origin); a drawn-but-scrolled-off draft lands through the one landing and returns the same way; the thread back arrow returns to the spot in one tap; Back during the jump's walk opens nothing over the restored spot; a quick-reply draft returns with its box put away, draft kept and chip re-offered.
- A real-router browser walk at phone size (412x915, fixtures only, never the live server) extending the cross-view back walk: thread A to a thread B draft, All to a thread composer draft, and thread A to a main-composer draft, each followed by Back (browser, system history traversal, and Ctrl+[) landing on the starting message within 0.5px on the first frame back and held across the per-frame trace; the walk is red against the pre-fix page build. The phone leg lands with the keyboard open; what the walk cannot emulate (the keyboard-dismissal press) is stated in the evidence.
- Evidence: the before-the-jump and after-Back screenshot pair, light and dark at phone size with the landing frame kept, inside the R16 matrix (light/dark × phone/desktop × keyboard open/closed, Discuss open), the R17 cannot-judge set stated beside it (traversal timing, focus order, staying put under load — covered by the trace and tests), and the advisory design review recorded. Focused suites and the page_build test green, then one gate on the coordinator's GO; landing only on the coordinator's word.

# Notes

Owner request 2026-12-05 2:40 AM ET via the coordinator; the number was pre-assigned. Fast track: a Step 1 plan with the full code map was sent to the coordinator before this file was committed, and code work follows the coordinator's word on it. The thread back arrow returning in one tap changes the behaviour pinned by the `#543` test in which leaving a jump's thread by its arrow leaves the jump for the gesture; that test is updated with the reason stated, so a link jump gains the same one-tap return the owner asked Draft for.

Related: `#819 voice-page-quoted-reply-and-draft-chip` and `#846 draft-chip-honest` (the chip and its off-screen rule), `#543 in-app-message-links` (the jump chain Draft joins), `#1082 documents-back-chain` (the same record for documents, and the in-page Back pattern), `#2617 vibe-talk-jump-target-stays-put` (the one landing), `#2273 vibe-talk-cross-view-back-lands-wrong` (a landing in place still takes its jump level), `#2623 vibe-talk-autoplay-back-to-previous-message`, `#2630 vibe-talk-reply-to-back-arrow`, `#2654 vibe-talk-search-hit-landing-shared-path`, ui-rules R12/R15/R16/R17.

## Resolution

Delivered with `#2884 vibe-talk-scheduled-send-and-drafts-list` landing 1, in the same push: this issue's commit ("make the Draft chip jump like a link, so Back returns where the reader was"), rebased onto main, then the Drafts list commit that builds on it. The rebase met `#2864 vibe-talk-react-keeps-reading` in `replysession.ts` and `main.js` (both add reply-session deps at the same place); it was resolved as the union, and on main the link jump with its side effects off is used only by the Draft path.

What landed is the Design above: every Draft chip move is a link jump on the one jump record, with no read start, Linked mark or linked status, and Back returns to the reader's spot; a jump return puts the floating quick reply away with its draft kept. The thread back arrow is unchanged (`#543` kept).

Verified at the landed tree:
- The page cases (R1, R3, R4, R5, L1, L3, S-a to S-d, with their negative controls) pass in the full voice_page suite.
- The cross-view Back walk passes 108/108 legs. Its four Draft legs were red on this issue's own page because their seeds picked thread B in the picker (which never lists it) and put the reply down by Esc (which no longer does). The landing 1 commit fixes the seeds.

Not verifiable here: the Android keyboard-dismissal press (a local walk cannot emulate it; the walk blurs the box instead, as its docstring says). The main-composer place jump stays with `#2819 vibe-talk-draft-main-composer-place-jump`.
