---
title: 'vibe-talk-thread-list-animation: gap-hold-close and pack-fly-unpack from the October proposal'
status: open
priority: 2
issue_type: feature
labels:
- vibe-talk
- ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-22 10:28 ET: "plan/proposal … gap … animate … fly behind", with the caution that "This is a tough one and I don't want to mess it up." The proposal shipped as `ai_docs/archived/transient/2026-10-22-thread-list-animation.md` and still says "proposal only, nothing implemented." No implementation issue was ever filed, which is how a finished plan became invisible.

What he asked for has two parts. In Unread only, marking a thread's last unread read shouldn't make the card vanish instantly; the gap should hold for a moment and then close. And when a reply promotes a thread to the foot of the list, his preference is that the card packs up, flies down behind the other cards, and unpacks at the foot with the new message, animating only what's on screen: "The stage for this play is just what's on screen." Pack-slide (#460, `9270e229`) and view stability (#612, `b6477d72`) reduce jumps, but neither implements pack-fly-unpack or the unread gap-hold-close.

# Design

Follow the proposal's own recommendation rather than redesigning it. Layout and scroll position settle at once exactly as today, and motion is a decoration painted over the settled layout with the Web Animations API, transforms, opacity, and one `z-index` (FLIP). View Transitions and height animation were both rejected in the proposal for reasons that still hold. Ship in its three steps: gap-hold-close with the engine, reduced motion, and tests; fly-behind for packed cards; then pack and unpack, with removal-plus-slide-in as the fallback when several threads move at once. Each step switches off by one stylesheet variable.

The proposal's code references predate the page refactor, so the first slice re-checks them against the current renderer. Its owner questions still need answers before the motion is tuned: how long the gap holds, whether a card from far above enters from the top edge, what happens while an inline reply is open in the moving thread, and what reduced motion shows. Ask them when the first slice is demonstrable, with defaults already chosen, rather than blocking the engine on them.

# Acceptance Criteria

- Unread only holds the gap briefly and closes it smoothly; a promoted packed card flies behind the others to the foot; an unpacked one packs, flies, and unpacks.
- Nothing off screen animates, the reader's anchored place never moves, and an open inline reply keeps its text and focus through every case.
- Reduced motion gets no travel, and browser walks assert the settled layout is identical with motion on and off.
- No wall-clock budgets gate this; tests wait on animation finish events.
