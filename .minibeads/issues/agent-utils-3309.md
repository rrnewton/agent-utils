---
title: 'vibe-talk-android-auto: plan the Android Auto surface and the car-mode half #547 does not cover'
status: open
priority: 2
issue_type: task
labels:
- vibe-talk
- read-aloud
- ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-21 09:20 ET: "research … Android auto … I don't want to build anything yet. Just planning." A chat answer evidently mentioned an "option two" and media tracks, because his reply refers to both, but no Android Auto issue, document, code, or commit exists on main at `d54e275c88`, so the planning itself was never recorded anywhere anyone can find it.

The later car-mode work doesn't cover this. #547 proposes a big-target car view in the phone browser and still awaits the owner's answers; it doesn't address Android Auto at all, and it doesn't consider a simultaneous big-button phone UI while the car screen is active.

# Design

Planning only, as asked. The document should compare the real options for getting read-aloud onto a car screen: Media Session metadata and transport controls from the existing PWA, a media-app wrapper that exposes channels or threads as browsable tracks, and a full Android Auto app with messaging templates. For each, it should say what the driver can actually do (hear a message, skip, reply by voice, know what's unread), what Google's driver-distraction rules forbid, what has to run where, and what it costs to build and keep. It should also settle how the car surface and the phone's big-button view from #547 coexist, rather than treating them as rivals.

Cite current platform documentation for every capability claim. A plan built on remembered APIs won't survive contact with the SDK.

# Acceptance Criteria

- A design document in `ai_docs/` compares the options above with a recommendation, and it's linked to the owner.
- The document states plainly which of pause, skip, voice reply, and unread awareness each option can and can't do.
- No build starts until the owner picks an option; #547's open questions are cross-referenced rather than re-asked.
