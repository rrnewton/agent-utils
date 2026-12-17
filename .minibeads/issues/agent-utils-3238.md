---
title: 'vibe-talk-reader-state: one intent, and a highlight that resyncs'
status: closed
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-17T17:56:58.928143399+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] Owner request 121 via au030-coord: "There are some very annoying reader bugs still plaguing me. For one thing the highlighted sentence definitely gets way out of sync just now. I've both seen examples of it running ahead by multiple sentences and of it staying still while the voice runs ahead. Also the pause resume is not a reliable state machine. I've seen instances where it is still speaking at me but the button says resume as though it's not already playing. I continue to have problems where I try to reply to something and it pops open the reply window and I want to talk but it's still talking at me. That part of the state machine needs to be Rock solid. Whenever we initiate a reply it must pause the reading."

Paused lives only on nowPlaying, so a loading, jumping or recovering read has no paused state: pauseForComposer returns false and the audio arrives over the reply window. The highlight maps elapsed speech onto an estimated pace and refuses to go backward, so a bad estimate sticks. One intent state that exists before audio does, plus a highlight that resyncs to arrived audio.

# Notes

Resolution: landed in 035fe7c5ce (vibe-talk 0.11.4), with the gate tests brought to the new contract in 8beaddff52.

The reader holds one intent, and it exists before the audio does. Paused used to live only on the playing read, so a read that was loading, jumping or recovering had no paused state at all: a reply window opened over it, and then the audio arrived and talked over the owner. Intent is set first and synchronously in every phase now, a jump and a recovery keep the hold while an ordinary stop clears it, a player starting under a hold cues up held and makes no sound, and the announce timer and the audio pump both check the hold before they speak or resume a suspended context.

Reply initiation itself pauses, on the press, before any window opens or microphone starts, and the focus choke point stays as the net for keyboard and dictation paths. The transport reads the same intent, so the button can't say Resume while the voice is running. The sentence light also resyncs to the speech that has arrived in both directions, bounded inside its segment, instead of holding the furthest share a short estimate reached and then standing still while the voice caught up.

Two limits worth stating. Stale timers are held off by checking the hold itself rather than by the intent's generation counter, which the player doesn't call, and there's no integration test that presses Reply during a loading read — the unit test covers the intent's transitions and the page test covers the light correcting backwards. Whether this is deployed to the owner's instance isn't something main can prove.
