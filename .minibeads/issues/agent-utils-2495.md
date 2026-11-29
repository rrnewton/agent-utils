---
title: 'vibe-talk-chip-strip-short-card-straddle: on desktop the selection chip strip of a short non-folded card straddles its bottom border and covers the next card header'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-28T14:48:00-05:00
updated_at: 2026-11-29T08:29:00-05:00
closed_at: 2026-11-29T08:29:00-05:00
---

# Description

Screenshot scene 92 (selection in a bullet card), re-shot on 2026-11-28 from main 53975472 (after fa283f7e closed #2187, #2195 and #2220), page build 4c9d40f9, 4 of 4 frames ok, all frames looked at.

On DESKTOP (dark and light) the selected card in the scene is a SHORT card that is not folded (selection text "so it is a sequ"). Its selection chip strip (WTF?, Quoted reply, x) sits across that card's bottom border and covers the left part of the next card's header: the next card's name reads "claude-q..." behind the strip.

What the same re-shoot showed as fine:
- The folded card's "(~N more words)" is not covered in any frame.
- On phone (dark and light) the next card below the folded card is not covered.
- #2203's clamp holds in all 4 frames: no doubled or overlapping preview lines.

Also seen on phone, not judged a defect by the reporter: the strip sits inside the folded card and hides most of its two bullet lines (fragments show to the right of the strip); the lines underneath are single, not drawn over each other.

Not known yet: whether this happens only for a short card (one whose height leaves no room for the strip below the selection inside the card), or for any selected card near its bottom edge; and whether phone widths can hit it with a different selection.

# Design

- Find where #2187's placement puts the strip for a selection whose last line is near the card's bottom edge. The strip should not cross into the next card: either keep it inside the selected card (growing the card's room for the strip while the selection is up), or place it fully clear of the next card's header, following #2187's above/below rule.
- Keep #2187's guarantees: one row, clamped in the viewport, clear of the selection handles.

# Acceptance Criteria

- Scene 92 (or a new scene) with a selection in a short non-folded card, desktop 1280 and phone 412, dark and light: the strip covers no part of the next card's header, and stays clear of the selection handles.
- A page test at desktop size for the exact geometry: the strip's box does not intersect the next card's header box when the selected card is short.
- The screenshot matrix per the UI rules (R16), with the before shots from main.

# Notes

Owner-UI candidate (owner rule 286 fast-track if the owner takes it). Found in the post-#2187 scene-92 re-shoot by the #2203 lane on 2026-11-28; that lane did not reopen #2187 (closed) and left filing to the lead coordinator. Related: #2187 (one-row chip bar clear of the handles), #2203 (folded card preview clamp), #2220 (rigid chip-group container), #2195 (WTF? chip lifecycle).

Closed: the wrong-recipient tap hazard is fixed and landed as 26eb1b25 on main (drawSelectionChip in vibe-talk/web/src/view/channel/quoting.ts refuses any place that would stand over a control of another card: above the words, or inside the selected card where above would cover the previous card; hit-test #2495 in vibe-talk/tests/js/page/replies.mjs, elementFromPoint probe 0 covered in 36 desk/phone cases against 20 on main). Deployed 26eb1b25 on 11-29 (deploy-history 8:13 AM ET, 15-minute watch clean, fix strings present in the release bundle).
