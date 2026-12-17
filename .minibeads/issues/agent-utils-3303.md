---
title: 'vibe-talk-coverage-gaps: represent possible missing messages explicitly, with a proposal for the owner'
status: open
priority: 0
issue_type: feature
labels:
- vibe-talk
- ui
- cache
- owner-ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-12-17 04:06 ET, the proposal half of a message whose fix half shipped within hours: "if there ARE unknown gaps… we should start to represent those explicitly… '(Potential missing messages in INTERVAL)'… more like a small yellow bar to the right… WDYT Come back to me with recommendations, explanations, and a proposal."

#3235 was filed at 04:01 ET for the earlier message and carries none of this. There's no trace of "Potential missing messages" or a yellow bar in issues, documents, or the changelog at `d54e275c88`. The server does know more than the page shows, which is what makes this worth doing: coverage claims, gap doubt, and incomplete-copy reasons already live in `vibe-talk/src/cache/` and `src/ops.rs`, and islands already draw gaps they know about. What's missing is the honest middle case, where vibe-talk doesn't know whether anything is missing and currently draws the conversation as if it were whole.

# Design

The deliverable he asked for is a proposal with recommendations, so write that before building the interface. It should separate the cases the server can actually distinguish: a known hole with bounded ends, an interval nobody has read, a channel whose push feed was down for a known stretch, and a thread known to be short. For each, it should say what the interval means, how precise it can be, and what pressing the marker would do, since a warning nobody can act on becomes furniture.

His sketch is a small yellow bar to the right rather than a banner across the conversation, and that instinct is worth keeping: uncertainty is a property of an interval, not of the whole screen. The proposal should show stills at phone and desk sizes, explain how the marker avoids crying wolf on a healthy channel, and state what makes a gap marker go away.

# Acceptance Criteria

- A proposal reaches the owner with the distinguishable cases, recommended representation, stills, and what each marker does when pressed.
- Once he picks: a channel with a real coverage gap shows it in place, a healthy channel shows nothing, and a browser walk covers both.
- No marker claims absence the server can't prove, and no marker survives the read that resolves it.
