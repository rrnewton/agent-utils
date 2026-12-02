---
title: 'vibe-talk-pinned-archived-style: a pinned message that is archived visibly changes style'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-30T15:47:00-05:00
updated_at: 2026-12-02T17:00:00-05:00
closed_at: 2026-12-02T17:00:00-05:00
---

# Description

Owner, 2026-11-30 about 2:57 PM ET: "Right now pinned archived vibe talk messages seem just as visible / light colored as unarchived messages. I would still like them to visibly change style when archived. Even tho they remain more visible and are not dimmed as much as the non pinnedessages"

So a pinned message that the reader has archived (Done) must look clearly archived, distinct at a glance from an unarchived message, pinned or not. It stays less dimmed than an archived non-pinned row: the deliberate "pinned stays more visible" treatment (pinned rows are revealed out of folded read runs and always stand as full rows, `#1850`) is kept, and a visible archived style is added on top. A selected or focused pinned archived row keeps the existing full restore.

Step 0 (in progress on this lane): the archived dress in `05-inbox-view.css` (`--row-opacity 0.42`, `grayscale(1)`, `--row-grey 1`) already names `#pinned-log` beside the other lists, and a cascade probe over the assembled sheet confirms it wins for a pinned archived row on paper. The owner's rows therefore are not getting that rule on the path the owner uses; the probe must walk the owner's paths (a pinned message in the channel list in Main and in All, Fold read on and off; archived by Done, by the `e` key, and by autoplay's auto-archive; and the pinned-only view) recording `data-pinned`, `data-archived` and the computed opacity/filter, and name the actual cause before any style code. A style-only fix that the same path also misses is not a fix.

# Design

- Cause first: name, with computed-style evidence on the owner's real paths, why a pinned archived row computes as unarchived today (the liaison's candidates: the row is not marked `data-archived` on that path — a pin-reveal redraw, or a client-side archive that does not re-dress the row; see `#1990 archive-single-row-dress`). The fix covers the cause.
- Style (liaison 1374, approved): a pinned archived row keeps `grayscale(1)` and `--row-grey 1` (archived at a glance) with `--row-opacity 0.68`, i.e. visibly dimmed against a pinned unarchived row (1.0) and less dimmed than an unpinned archived row (0.42). Selected or focused, the existing full restore still wins. The new constant gets a `TUNING_BANDS` entry in `tests/js/page/fixture.mjs` in the same commit if the page-constant check covers it.
- Check: the four-state test (pinned archived, pinned unarchived, unpinned archived, unpinned unarchived) runs on the owner's real paths, not as a selector-only check; on current main it must fail by showing the owner's symptom (pinned archived computing 1.0 on that path).

# Acceptance Criteria

- On the owner's paths, a pinned archived row's computed style differs from a pinned unarchived row's and is less dimmed than an unpinned archived row's; the four-state test passes and fails on main with the owner's symptom.
- Selected/focused on a pinned archived row restores full strength, as today.
- All `tests/js` pass; the evidence matrix (light and dark, phone and desktop, keyboard open and closed, Discuss open, plus selected/focused on a pinned archived row) and an advisory design review are filed as file paths.
- R16/R17 of `vibe-talk/docs/ui-rules.md` are honoured for the changed surface.

# Notes

Filed 2026-11-30 by mu-pinarchive for coordb; the number was pre-assigned. Owner ask 2026-11-30 2:57 PM ET; liaison spec 1344, look approved in liaison 1374. Related: `#206 pin-message`, `#1850 vibe-talk-fold-separator-shows-pinned`, `#1990 vibe-talk-archive-single-row-dress`.

Landed on main 2026-12-02 as `27c84e891a670d91be46f3c491698ba8d21de96c` (gate row `1796235394294555517-899e2ac1` PASS, the pinned-archived walk green inside it). Live after the cert-batch deploy; this issue stays open until then. Follow-up left open by liaison 1446: deepening the light-theme greyed ink if the owner finds the 0.68 tier too faint once live.

## Resolution

2026-12-02: closed. Landed on main as c92651820 (a pinned archived row looks archived, less dimmed than an unpinned one), c259ac9b8 and 27c84e891 (the pinned-archived walk). The change is live on the team's vibe-talk instance since 4:56 PM ET 2026-12-02 (release d1bcbd04, deploy acf78340 -> d1bcbd04; liaison verified). The follow-up named above (deepening the light-theme greyed ink if the owner finds the 0.68 tier too faint) is not part of this close; it gets its own issue if the owner asks for it.
