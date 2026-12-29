---
title: 'elevenlabs-marker-drift: the sentence marker drifts from the ElevenLabs voice at 120%'
status: closed
priority: 0
issue_type: bug
assignee: wrkbox
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-29T15:07:29.539479836+00:00
updated_at: 2026-12-29T16:44:41.115319545+00:00
closed_at: 2026-12-29T16:44:41.115319545+00:00
---

# Description

[galaxy-preview wrkbox] Owner UI P0 177 (2026-12-27, exact words): "On the open source installation, I'm using 11 Labs and I'm also having problems where the reading marker drifts from what is actually being read. I wonder if part of the problem is that I have pacing set to 120%, but maybe the advancement of the cursor is not synchronized with pacing or there must be some other way in which they're getting out of sync. Of course, play and pause must affect them precisely and not break their syncretization"

The answer to the owner's question is the second half of it. The pace does reach the voice — ElevenLabs speaks 120% itself (`stretch.rs` clamps the vendor to 0.7–1.2 and only stretches past that), the page bakes the pace into the ticket, and a mid-read change re-reads the block at the new pace — but nothing tied the cursor to that audio. The block marker already followed the audio clock (#3398 highlighted-paragraph-hold) and the sentence light resynced to arrived audio in both directions (#3238 vibe-talk-reader-state, #2986 vt-reader-highlight-sync), yet inside a block the light decided boundaries by character share alone, and the look read the raw audio clock where the block announcement already waits for the samples to reach the speaker.

# Design

One audio-position cursor for the sentence light. The streaming player records the quiet stretches inside the audio it actually schedules, on the audio clock, beside the loud stretch it already records; a pure core rule places each boundary on the pause the voice left near its character share, in order and each pause once, and it keeps the share itself where the audio holds no such pause. The boundary is where the pause ends, so the marker moves when the next words start, while the match judges a pause by its middle, because a share estimates where the text boundary falls in the whole stretch. The cursor reads the clock at the speaker, output latency out. Pausing holds the light where it stood, and resuming looks again from the audio position rather than from any wall time the hold spent.

## Resolution

[galaxy-preview wrkbox] Delivered in vibe-talk 0.36.1, sequenced after #3505 reader-exact-resume at 0.36.0. The cursor sits inside that lane's `sentenceAt`, so the light and the captured place can't name different sentences, and it reads `speakerNow()` with the route's latency out exactly once. The first version passed cold review on its code and blocked on evidence, and the measurement that followed changed two things.

No ElevenLabs audio was lawfully to hand — no cache, fixture or sanctioned local service on this host, and nobody bought any — so the pauses were measured on the closest real speech: local Piper synthesis with the public-domain LJSpeech voice over ten reader-shaped blocks at 100% and 120%, true onsets known from deterministic per-sentence synthesis, plus a public-domain LibriVox human reading for breath, reverb and room. Commas and table colons pause as long as sentences do, so 150 ms separates word stops from clause pauses rather than sentences from commas, and the 850 ms window stands because the shares themselves missed by −936 to +365 ms. Matching a pause's end let a table label's colon steal a cell and put a numbers block's true pause outside the window; matching its middle put all 54 measured boundaries within 51 ms, median 15 ms. One 10 ms breath blip inside a human paragraph pause no longer cuts it in two, and a sentence squeezed between an evidenced boundary and its share still gets its time.

Pacing identity is tested directly rather than inferred: a block read at 100%, the pace changed to 120% mid-read, the same block re-read on tickets at 1.2 with completely different sentence divisions and entered at the scaled words already heard rather than replayed, and the marker on the new audio's pauses from there while wall time and a hold just before a boundary spend none of it. Table cells take the cursor too, and now have a page test with pauses in the audio.

Unverified, and worth saying plainly: a real ElevenLabs block. If that voice leaves sentence pauses under 150 ms at some pace, or delivers its PCM far below full scale, boundaries there keep their share or can take a nearby comma, which is the old drift bounded rather than a new failure. There's still no boundary event on this wire.

# Acceptance Criteria

- A read at 120% whose sentences are not said at one rate, with the voice's own pauses between them, lights each sentence when its speech reaches the speaker and not before, measured against the scheduled audio rather than a sleep.
- The cursor holds through a pause that outlasts its timers and resumes on the same sentence, then advances only when the audio does.
- Audio with no sentence pause near a boundary keeps the character-share light, and a stall, a burst and a resumed skip keep their #3238/#2986 behaviour.
- Focused page tests, the full voice_page suite, and the highlight stills pass. No gate and no deploy in this packet.
