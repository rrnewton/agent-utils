---
title: 'vibe-talk-reader-state: one intent, and a highlight that resyncs'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T17:56:58.928143399+00:00
updated_at: 2026-12-17T17:56:58.928143399+00:00
---

# Description

[galaxy vt-snippet030] Owner request 121 via au030-coord: "There are some very annoying reader bugs still plaguing me. For one thing the highlighted sentence definitely gets way out of sync just now. I've both seen examples of it running ahead by multiple sentences and of it staying still while the voice runs ahead. Also the pause resume is not a reliable state machine. I've seen instances where it is still speaking at me but the button says resume as though it's not already playing. I continue to have problems where I try to reply to something and it pops open the reply window and I want to talk but it's still talking at me. That part of the state machine needs to be Rock solid. Whenever we initiate a reply it must pause the reading."

Paused lives only on nowPlaying, so a loading, jumping or recovering read has no paused state: pauseForComposer returns false and the audio arrives over the reply window. The highlight maps elapsed speech onto an estimated pace and refuses to go backward, so a bad estimate sticks. One intent state that exists before audio does, plus a highlight that resyncs to arrived audio.
