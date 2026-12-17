---
title: 'vibe-talk-summaries-banner-dismiss: dismiss the summaries health banner per failure, synced'
status: closed
priority: 1
issue_type: feature
assignee: mu-bannerdismiss
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-02T10:09:38-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner thread 446 via the liaison 1480 (owner-UI fast track): the
"Summaries may be incomplete" banner cannot be dismissed and takes screen
space. Today the banner is raised in exactly one place,
`vibe-talk/web/src/view/settings/clientconfig.ts` (the `createClientConfig`
applier): it writes `` `Summaries may be incomplete — ${warning}` `` into
`#summarizer-health-detail` and sets `#summarizer-health-banner.hidden =
!warning`, where `warning` is the trimmed `summarizer_warning` from the
client-config answer (server: `summarizer_warning` in
`vibe-talk/src/contract.rs`, filled from the summariser health headline in
`vibe-talk/src/http/api.rs`). The banner markup
(`vibe-talk/web/voice.html`, `#summarizer-health-banner`) has no control
on it, so once a deployment's summariser is degraded the banner stands on
the main screen until the server recovers — there is no way to say "I have
seen this one".

Wanted, exactly as told to the owner:

1. An × on the banner closes it. The SAME failure (same warning
   text/class) does not re-open it; a NEW, different failure does.
   Dismissal persists per owner across reloads, server-side with the other
   owner prefs.
2. While dismissed, a small header marker keeps the warning one tap away;
   it never covers text.
3. A dismissal clears when that failure clears — no warning of that class
   for one full refresh — so a later recurrence after a recovery shows
   once again; a flapping failure inside one outage stays dismissed
   (liaison 1484).

# Design

Failure identity (page-side, pure, unit-tested): the server headline
(`vibe-talk/src/summarize/health.rs`, folded by `merge_thread_naming`)
has four shapes — (a) `thread names delayed: Slack rate limit`,
(b) `thread names delayed: N threads unnamed, naming paused on M
channels` (volatile counts), (c) `using <active> for <kind>: <primary>
failed: <error>`, (d) `summaries degraded for <kind>: <primary> failed:
<error>`. Exact-text identity would re-open the banner on every count or
error-word change, so the identity is class+kind: `rate-limit`,
`thread-names-starved`, `fallback:<kind>`, `degraded:<kind>`, and
`other:<exact text>` for anything unrecognised. The same failure keeps
one identity; a new failure (different class, or same class for a
different kind) has a different one.

Storage: one new synced client-settings key,
`vibe-talk.voice.summarizer-banner-dismissed`, holding the dismissed
identity string (absent = nothing dismissed), added to `SYNCED_KEYS` in
`vibe-talk/src/client_settings.rs` and to `SYNCED_SETTING_KEYS` in
`vibe-talk/web/src/core/settings/keys.ts`, in the same relative slot
#2714 vibe-talk-glossary-hide-terms uses for its key (after
`vibe-talk.voice.doc-states`); whoever lands first, the other rebases —
different keys, same lists. Writes are ordinary replica writes to
`localStorage` under the key; the existing settings reconciler
(`vibe-talk/web/src/core/settings/sync.ts`, pushed by the `settings` live
event and applied per key through `applySyncedSetting` in
`vibe-talk/web/src/view/settings/sync.ts`) carries them to the server
(`PUT /api/v1/client-settings`) and to other open clients. No new route,
event, or contract type. Server-side rather than local because dismissal
is an owner choice like the per-document star/hide state (#1265), not a
per-device Screen-and-keys choice: phone and desktop must agree. A remote
dismissal or clear arriving on the `settings` event re-renders the banner
from the last warning the page applied.

Page behaviour, all inside the one applier that raises the banner today:

- No warning: banner and marker hidden.
- Warning whose identity differs from the stored one (or none stored):
  banner shown, with an × chip (`aria-label` "Dismiss", glyph × — the one
  dismiss glyph, R8; 48px target, R9; the page's existing `.chip`
  surface, R15).
- × pressed: the identity is stored under the synced key, the banner
  hides, and the marker shows.
- Warning whose identity equals the stored one: banner hidden, marker
  shown. The marker is a small in-flow chip in the banner's own slot at
  the head of `#screen-main`, labelled "Summaries may be incomplete" —
  never floating, so it never covers text; tapping it clears the key and
  re-shows the banner (status as a chip, detail one tap away, R5).
- Clearing on recovery: "one full refresh" is one full
  `createClientConfig` apply pass carrying the client-config answer —
  today that is a sign-in or the welcome screen's Check again; no
  periodic client-config poll exists. On any apply whose warning
  identity differs from the stored dismissal (a different failure, or no
  warning at all), the stored key is cleared at that point, through the
  same synced write, so phone and desktop agree. A failure that flaps
  away and back between two applies is never observed absent, so its
  dismissal stands.

UI rules (`vibe-talk/docs/ui-rules.md`, loaded whole): R5 (marker chip),
R8 (× everywhere), R9 (48×48 target), R10 (4/8 spacing), R15 (reuse
`.banner`/`.chip`), R16 (screenshot matrix: light/dark × phone/desktop ×
keyboard open/closed, Discuss open; banner open, dismissed, and marker
states), R17 (name what stills cannot prove, beside the matrix). The
advisory design review runs over the matrix before evidence is sent.

# Acceptance Criteria

- Dismiss: pressing × hides the banner; the same warning applied again
  (identical text, and — for the volatile-count headline — changed
  counts) keeps it hidden.
- New failure: a different class, or the same class for a different kind
  (including `degraded:<kind>` becoming `fallback:<kind>`), re-shows the
  banner.
- Reload: dismissal survives a reload on the same device, and a second
  device holding the synced value starts dismissed.
- Recovery: a full refresh with no warning of the dismissed class clears
  the dismissal (the synced key is removed, so phone and desktop agree);
  the same class recurring after that shows the banner again.
- Flap: the warning absent for less than one full refresh (never observed
  absent by an apply) and then back keeps the banner dismissed.
- Marker: while dismissed, the in-flow marker is visible and never
  overlaps message text; one tap re-opens the banner with the current
  warning text.
- The existing degraded-summariser fixture test still passes; all of
  `node --test 'tests/js/**/*.test.mjs'` passes; no new numeric page
  constants, or any that appear carry `TUNING_BANDS` entries.
- Screenshot matrix (light/dark, phone/desktop, keyboard open/closed,
  Discuss open) of banner open, dismissed, and marker states, with the
  advisory design review's findings answered in the handoff.

# Notes

Pre-assigned to lane mu-bannerdismiss; owner-UI fast track, owner thread
446 via the liaison 1480. UI rules and Step 0 verified against the code
at github/main e567529c3 (banner raise point, headline shapes, synced-key
store, per-key live apply). Overlap with #2714 vibe-talk-glossary-hide-terms
(mu-glosshide): both add one synced key to the same two lists and touch
`view/settings/`; different keys, rebase whoever lands second. Evidence
builds are booked one at a time on the coordinator's word (disk hold);
landing is direct to main on the coordinator's word only, after one
owner-priority path-selected gate.

Breach, recorded 2026-12-04 (liaison 1688): the screenshot-matrix evidence
run for this issue ran OUT OF TURN — booked by the lane
(mu-bannerdismiss-2720-matrix2) with no coordinator slot message and no
disk step, overlapping the #2644 and #2625 evidence runs, at 3.05e9 bytes
measured. The liaison counted the matrix as evidence rather than spend
the disk twice; in-turn checks (BUILD.txt naming the shot commit, the
served asset names from the run's server log, the matrix and missing-cell
notes) still apply. From then on, evidence runs start only on the
coordinator's slot message naming the lane.

## Resolution

Closed 2026-12-17 in tracker reconciliation at d54e275c88. 4574647ba9
shipped per-failure dismissal: class-and-kind identity in
core/settings/healthbanner.ts, one synced client-settings key, an in-flow
marker one tap from the warning, and clearing only on a full refresh that
saw a different failure or none, so a flap inside one outage stays dismissed
and a recurrence after recovery shows again.

The page test in tests/js/page/rows.mjs walks dismiss, same failure,
volatile counts, degraded to fallback, recovery and recurrence, with a
reload leg beside it, and summarizer_health_browser.py covers dismiss,
reload and a new trouble in Chromium. The matrix is counted in the Notes
above, and eab953bf7a answered the design review's R9 finding. #2984 later
compacted the banner to one line on top of this dismissal, which is its own
open issue rather than residue here.
