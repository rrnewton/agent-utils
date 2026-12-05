---
title: 'vibe-talk-pill-covers-text-keyboard-up: the freshness pill floats over message text with the keyboard up'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-01T08:00:00-05:00
updated_at: 2026-12-01T08:00:00-05:00
---

# Description

[watermelon-full-preview] Owner rule: floating notes may not cover text. With the phone keyboard open, the freshness pill (for example "Discord is slow to answer · showing messages from 16:09") floats over message text. Pre-existing on main (seen on b852e8566): the placement is the standing #1320 float anchor. Evidence on main: a 412x460 dark still, composer focused, pill over the head message's text.

The pill is placed by `#channel-freshness-anchor` (vibe-talk/web/styles/voice/09-to-do-view.css): a zero-height line at `margin-top: var(--float-line)` (`--float-line`/`--freshness-top`/`--freshness-box` in vibe-talk/web/styles/voice/00-frame.css), holding `#channel-freshness`, `#page-update` and `#search-float` over the head of `#scroll-area`. No band is reserved (#1320), and `floatingClearance` (vibe-talk/web/src/view/channel/replyarrows.ts) only keeps landed rows clear; a row resting at the head, or passing the head, is covered. The keyboard path (`visualViewport`, `--keyboard-inset` in vibe-talk/web/src/view/composer/keyboard.ts) lifts the composer and foot floaters but never changes the head anchor, so keyboard-up leaves the pill over the first visible text.

Sibling under the same rule, confirmed and numbered #2672 vibe-talk-reading-note-covers-text: the floating "reading from the first message on screen, and it archives when it finishes." note in read-aloud (vibe-talk/web/src/view/voice/readingacts.ts, said on `#status-line` via vibe-talk/web/src/view/shell/notices.ts) covers the top row of the next message card, on main a55440575 and on #2624 (stills in ~/agent_scratch/mu-chunknav/main-note-check/shots/). It gets the same shared treatment, not a per-note special case. Proposed land order: one shared-path code change covering both notes, gated once, closing both issues; neither note lands a private fix first.

Scope addition (liaison 1450): the floating "1 message marked as dealt with here" toast (vibe-talk/web/src/view/channel/doneact.ts, said on `#status-line`) also sits over message text. It is in this issue's scope under the same shared placement path, with its own check in the evidence walk (red on main, green on the fix); no per-note placement for it.

# Design

- One shared path for placing floating notes (owner DRY rule): every floating note at the head or foot of a list is placed by the same measured-clearance mechanism that already keeps foot floaters clear (`--scroll-tools-clearance`, `--read-steer-clearance`, `--chips-foot`), extended to the head.
- Rule: a non-idle floating note never covers text. While such a note is up, the list reserves its measured height plus the landing gap at that edge (head notes at the head, foot notes at the foot), so the first or last resting row stands clear; landed rows already use `floatingClearance` and keep doing so through the shared measurement. Idle confirmations keep the #1862 treatment (announced, `data-idle`, not floated) and reserve nothing.
- The freshness warning pill (stale, slow, offline, failed) is a non-idle note: while it shows, the head of the channel list reserves its room; while it does not show, no band is reserved, so #1320's no-persistent-band and #1210's no-shift for showing, clearing or rewording a current pill stand.
- The read-aloud "reading from the first message on screen" note goes through the same path: either announced-not-floated if it is idle information, or counted in the shared foot clearance while it draws. No per-note placement code.
- Reuse the existing landing gap (`REPLY_LANDING_GAP_PX`, 8px) for the clearance gap; no new page constant. If a distinct constant proves necessary, it gets a `TUNING_BANDS` entry in vibe-talk/tests/js/page/fixture.mjs in the same commit.
- Files expected: vibe-talk/web/styles/voice/09-to-do-view.css and 00-frame.css (head anchor), the shared clearance owner in vibe-talk/web/src/view/channel/replyarrows.ts or the geometry owner, vibe-talk/web/src/view/channel/freshness.ts and vibe-talk/web/src/view/shell/notices.ts only if the shared marking needs it, plus page tests, the keyboard/floating-chip browser walks, and fixtures. Local fixtures only; never the live page or a live-server request.

# Acceptance Criteria

- With the keyboard open (phone 375 and 412, light and dark) and closed, with the freshness pill showing, no pixel of the pill overlaps any message text, proved by a DOM rect check in the browser walk, not by eye; the same scenes on main show the overlap (negatives).
- The same no-overlap rule holds for the read-aloud "reading from the first message on screen" note under the shared path.
- Showing, clearing or rewording a current (idle) pill still moves nothing (#1210, #1320 stay green); no persistent band while no warning note is up.
- Screenshot matrix: light/dark, phone/desktop, keyboard open/closed, Discuss open, with BUILD.txt (tree and bundle fingerprint) beside the stills, and a fresh advisory design-review subagent pass over the stills in the evidence.
- All tests/js pass (`node --test 'tests/js/**/*.test.mjs'` with fail counts checked), focused page suites green, then the path-selected owner-priority gate after the coordinator's GO and the liaison's OK on the evidence. Deployment is the coordinator's.

# Notes

Owner fast track, 2026-12-01. Pre-assigned to mu-pillkb. Related: #1320 no-freshness-band, #1210 ui-stability-no-async-shift, #1862 vibe-talk-floaters-off-text, #2582 freshness-pill-blames-provider (the pill's wording, landed), #2624 (the read strip, nearby page code), #2614 (nearby page code). UI rules R10, R11, R16, R17 apply.
