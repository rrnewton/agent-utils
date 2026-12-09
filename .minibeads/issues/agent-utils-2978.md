---
title: 'vt-reader-highlight-sync: light the sentence by the speech alone, never backward'
status: open
priority: 1
issue_type: feature
assignee: vt-page
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-09T00:00:00-08:00
updated_at: 2026-12-09T00:00:00-08:00
---

# Description

Owner P0 (au030 package reader-highlight-sync): "the tracking between which
sentence is highlighted inside the text block and what it's actually reading
has gotten worse and it can be quite off. In fact, sometimes it seems to
even fail to move monotonically forward within a larger paragraph, but I'm
not sure if I saw that or not."

He saw it. Measured in Chromium: head/tail silence and cold pre-roll counted
as text (transitions up to 0.82s early), a Discuss timestamp citation held
the light ~1.8s though #1823 dropped it from speech, and a burst chunk past
a short streaming estimate moved the light backward (order [0,1,2,3,1,2,3]).

Fix: the player reports its loud stretch and speech offset; speechPosition
maps text onto speech only (gaps and stalls say nothing); the share never
goes back inside one read's segment; the learned rate is speech-only,
character-weighted, keyed by pace+source+voice; citation-free sentence
weights. No TTS boundary event exists on the wire, so a streaming first
block still rides the estimate until it arrives whole. Browser walk
registered as vibe-talk.check.read-highlight-sync-browser (210).
