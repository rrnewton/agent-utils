---
title: 'vibe-talk-glossary-hide-terms: hide a glossary term from message text, per owner, synced live'
status: open
priority: 1
issue_type: feature
assignee: mu-glosshide
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-02T08:20:55-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner thread 445 via the liaison 1474 (owner-UI fast track): a glossary term
the owner is tired of seeing underlined should be hidable, without losing the
definition. Today every known term from `GET /api/v1/glossary/terms` is linked
in message text by the glossary view (`vibe-talk/web/src/view/channel/glossary.ts`:
`fetchTerms` then `linkTermsIn` over `#discord-log` and `#pinned-log`, one
`<button class="glossary-term">` per match), and a tap opens the definition
pop-up (`vibe-talk/web/voice.html` glossary popover; `#2233` full-screen
glossary in `glossarypanel.ts`). There is no way to say "stop linking this one
for me".

Wanted, exactly as told to the owner:

1. A Hide button in the glossary definition pop-up. A hidden term is no longer
   underlined or clickable in message text, in all channels. Its definition
   stays in the glossary data for agents, Discuss and summaries (hide is
   display-only).
2. Settings: a "Hidden glossary words" list with Unhide per word.
3. The full Glossary screen still lists hidden terms, marked hidden, with
   Unhide.
4. Stored server-side per owner (phone and desktop agree), pushed to open
   clients by a live event (no polling). Hide/unhide applies without a reload.

# Design

Storage (coordinator ruling on the Step 0 note): one new synced client-settings
key, `vibe-talk.voice.glossary-hidden`, holding a JSON array of display terms
(compared normalized: words joined by one space, lower case), added to
`SYNCED_KEYS` in `vibe-talk/src/client_settings.rs` and to
`SYNCED_SETTING_KEYS` in `vibe-talk/web/src/core/settings/keys.ts`. Writes go
through the existing `PUT /api/v1/client-settings` and reach other open
clients as the existing `settings` live event (`EVENT_SETTINGS` in
`vibe-talk/src/live.rs`, taken by the page in `view/channel/livestream.ts` and
applied through `view/settings/sync.ts`); no new route, event or contract
type, and no polling. This mirrors the per-item precedent
`vibe-talk.voice.doc-states` (#1265 documents-star-hide). The server keeps
serving every term from `GET /api/v1/glossary/terms`; the page alone decides
not to link hidden ones, so agents, Discuss and summaries are untouched.

At the per-value limit (`MAX_VALUE_BYTES`, 64 KB in `client_settings.rs`): a
hide that would push the stored list past the limit is refused by name — the
term stays linked, the refusal is shown where the Hide was pressed, and the
list is never truncated silently.

Page behaviour:

- The glossary view holds the hidden set (normalized). `linkTermsIn` skips
  hidden terms; hiding unwraps that term's live `.glossary-term` buttons in
  the channel and pinned lists back to plain text, unhiding links it again —
  both without a reload, in every channel (linking is channel-independent).
- The pop-up gains a Hide button (short label, R4; quiet beside Glossary and
  the close control, R3; at least 48x48 CSS px, R9; the existing popover
  surface, R15 — `vibe-talk/docs/ui-rules.md`). Hiding closes the pop-up.
- The full Glossary screen still lists hidden terms in their alphabetical
  place, marked with a Hidden badge, each with an Unhide button; search still
  finds them.
- Settings gains a "Hidden glossary words" group in the Messages section
  (the server-side section, so the list syncs): each hidden word with an
  Unhide button, and an empty state when nothing is hidden.
- A remote change arriving on the `settings` frame applies the same way: the
  Settings list, an open Glossary screen and the message links all follow,
  with no reload.

No new `const X = <int>` page constant is planned in `vibe-talk/web/src`; if
one appears it gets a `TUNING_BANDS` entry in
`vibe-talk/tests/js/page/fixture.mjs` in the same commit.

Stacking: this lane stays on `github/main`. #2613 (pinned archived style)
touches no file here; #2617 (jump target stays) touches
`web/src/app/main.js` and `web/src/view/channel/index.ts` in different hunks
from this lane's wiring there. Whoever is ready first lands; the other
rebases onto the landed tip and re-runs its focused tests before its gate.

# Acceptance Criteria

- Fixture tests prove: hide -> the term is not linked in message text;
  unhide -> linked again; the hidden list persists across a page reload; a
  hide on one client reaches a second client through the `settings` live
  frame with no reload; and a hide that would exceed the per-value limit is
  refused by name with nothing truncated.
- All `tests/js` pass: `node --test 'tests/js/**/*.test.mjs'` (a glob).
- The screenshot matrix (light/dark, phone/desktop, keyboard open/closed,
  Discuss open) covers the pop-up with Hide, the Settings hidden-words list,
  and a message before/after hiding; an advisory design review over those
  stills is filed with the evidence, citing UI rule numbers (R16/R17).
- The glossary data itself is unchanged: hidden terms remain in
  `GET /api/v1/glossary/terms`, and Discuss/summaries warm-up content is
  unaffected.
- Evidence (stills plus BUILD.txt from the exact sha) goes to the
  coordinator, who passes it to the liaison; landing waits for the
  coordinator's word.

# Notes

Filed 2026-12-02 by mu-glosshide (Step 0). Owner request: owner thread 445
via the liaison 1474; live-push requirement from owner 439 (no polling).
Step 0 verified on base 98742f83c: glossary linking in
`web/src/view/channel/glossary.ts`, full-screen glossary in
`glossarypanel.ts`, popover markup in `web/voice.html`, terms route in
`src/http/api.rs` (`glossary_terms`), per-owner settings in
`src/client_settings.rs` with the `settings` live event in `src/live.rs`.
Related: #2156 vibe-talk-wtf-glossary-lookup, #2233 vibe-talk-glossary-popup,
#457 settings-server-side, #1265 documents-star-hide, #2613
vibe-talk-pinned-archived-style (no file overlap), #2617
vibe-talk-jump-target-stays-put (same wiring files, different hunks).

## Reconciliation 2026-12-17 — shipped, second-client test still owed

8e0052ed84 shipped Hide, the synced vibe-talk.voice.glossary-hidden key,
Settings Unhide and the Glossary Hidden badge, display-only so the terms
route, Discuss and summaries are untouched. A hide past the 64 KB limit is
refused by name with nothing truncated, and page tests cover hiding,
persistence, the refusal and reload. #3228 later restyled the button with
its own walk.

Residue: the named second-client test doesn't exist. The settings frame does
call glossaryHidden() in view/settings/sync.ts, but no test drives a hide
from one client to another, and unhide is asserted as storage going empty
rather than the term linking again. The advisory design review and BUILD.txt
aren't recorded either, though the landing commit records scene 160 and 110
stills. One fixture test for the live frame closes the substance of this.
