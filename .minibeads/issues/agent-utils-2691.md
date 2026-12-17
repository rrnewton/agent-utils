---
title: 'vibe-talk-thread-list-pack-unpack-last-k: one Packed/Unpacked toggle, Last K control, one shared fold line that counts unread honestly'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-01T12:47:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

In the Thread list, the Unpack chip goes round three states (Pack all, Unpack unread, Unpack all; `#440 thread-card-pack-toggle`). On a big thread the unpacked states make the list useless: every thread's whole history stands open at once, and there is no way to say "show me only the latest few replies of each thread". The owner (2026-12-01) asks for the tri-toggle to become a single Packed/Unpacked toggle, with Unpacked gaining its own controls for how much stands open: Unpack All, or Unpack Last K, where K is a number field defaulting to 3. "Unpack unread" is dropped (kept easy to add back as a third option).

Every folded run also gets one shared fold line, centred, labelled "N folded messages, M unread" (M omitted when 0), with First 5 / Last 5 peel controls that reveal five more messages from either edge without expanding everything. Today the fold rendering is copied: the thread-list card runs, the Fold read runs over messages, and the Shift+O manual folds each label themselves, and the manual fold's label always says "read messages" — pressing Shift+O on unread, unarchived rows falsely calls them read. The packed runs' count of unread messages must come from the one thread unread fold (`#2632 vibe-talk-thread-unread-count-one-fold`), not a new count.

Rule 370 holds throughout: toggling Packed/Unpacked, changing K, and peeling never move the row being read.

# Design

- `vibe-talk/web/src/present/rows/packing.ts` (`createCardPacking`) owns the choice as today: the three-state cycle becomes Packed/Unpacked, plus an Unpacked scope of All or Last K and the K value. Both persist through the same device storage and server settings sync as the current Unpack state (`#457 settings-server-side`); an older page's kept "unread" reads as Unpacked Last K so no kept choice is lost. Dropping "unread" removes its grey read-card edge with it. Adding a third scope back later is one entry in the scope list.
- The default K is one named page constant with a `TUNING_BANDS` entry in `vibe-talk/tests/js/page/fixture.mjs` in the same commit, as every new page constant requires.
- One fold component serves all three folds: the centred line and its First 5 / Last 5 peels in `vibe-talk/web/src/view/channel/readrunlines.ts` (`createReadRunLines`), labelled from one wording in `vibe-talk/web/src/present/rows/labels.ts` — "N folded messages, M unread", M from real per-message read state, omitted at 0. The thread-list card runs (`cardruns.ts`), the Fold read runs over messages and unpacked blocks (`readcore.ts`, `unpackblock.ts`), and Shift+O's manual folds (`foldkeys.ts`, the `foldedOnes` set) all place through it; their separate label wordings (`readRunText`, `cardRunText`) are replaced, not kept beside it. Reuses `#1538` (peel five at a time), `#1718` (button margins) and `#2419` (centred label, rule not through the label); the search-unmatched seam lines are a different line and stay.
- The Shift+O bug is the shared label's fix: a fold's count and unread count are computed from the rows it actually folds (`rowIsRead` per row), so a manual fold of unread rows says "N folded messages, N unread" and never "read".
- In Unpacked Last K, each thread's unpacked block (`unpackblock.ts`) draws its newest K messages and folds the older held ones into the shared line at the block's head; peeling First 5 / Last 5 reveals five at a time from that line while the rest stays folded, and Unpack All draws the block as today. Per-thread card choices (`#440`) still outrank the toggle until it is pressed again.
- The row being read never moves: the toggle and K changes redraw through the existing card-place keeping (`keepingCardStill` / `keepingCardPlace`), and peels reveal below the reading row, proven by a frame trace at the 0.5px threshold.

# Acceptance Criteria

- The Thread list offers one Packed/Unpacked toggle (chip and `u`); Unpacked shows All | Last K controls with K a number field defaulting to 3, and the choice and K survive a reload and a second device through the settings sync.
- On a 200-message thread, Unpacked Last 3 shows several threads' latest replies on one phone screen at once; Unpack All draws the whole thread as before.
- Every folded run — thread-list card runs, Fold read runs, Shift+O manual folds, and the older messages folded by Last K — is the same centred line, "N folded messages, M unread" (no "M unread" at 0), with First 5 / Last 5 peels that reveal five from either edge and leave the rest folded.
- A Shift+O fold over unread, unarchived rows never says "read"; mixed runs count read and unread correctly.
- Toggling, changing K, and peeling move the row being read by at most 0.5px in a frame trace.
- Evidence: walks on a 200-message thread, negative walks on main (the tri-toggle, the false "read" label), the full UI matrix (light/dark, phone/desktop, keyboard open/closed, Discuss open) from the gated head, all `tests/js` green, and an advisory design review against `vibe-talk/docs/ui-rules.md`.

# Notes

[watermelon-full-preview] Filed 2026-12-01 by mu-packk from the owner's 12:01 PM ET request the same day. Nearby lanes: `#2618` (the reply dot gathers; landed) and `#2632 vibe-talk-thread-unread-count-one-fold` (in progress) — the "M unread" count is that issue's one fold over the page's read state, consumed here, never recounted. UI rules R9, R11, R12, R16 and R17 apply.

## Reconciliation 2026-12-17 — behaviour done, evidence clause unmet

ab8bd78e08 shipped the one Packed/Unpacked toggle with All or Last K
(default 3, synced, kept "unread" becoming Last K) and the single fold line
in present/rows/labels.ts, counting unread from real read state for card
runs, Fold read runs, Shift+O folds and Last K tails alike. d00d7ddd96
added the incremental card press and the N unread press. Page tests, browser
scenes and the pack-stillness trace cover the behaviour.

Residue is evidence only: the acceptance asks for a 200-message thread with
several threads' latest replies on one phone screen (the fixture has twelve
replies), a 0.5 px frame trace for changing K and peeling as well as
toggling, negative walks on the old page, the full UI matrix from the gated
head, and an advisory design review. None of those is recorded. If the
coordinator waives the matrix for shipped behaviour, the 200-message and
peel-trace legs are the ones worth actually running.
