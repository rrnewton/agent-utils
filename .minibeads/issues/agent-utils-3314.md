---
title: 'vibe-talk-generic-realtime-voice: a landed-services conversation provider so the voice agent works for other people'
status: open
priority: 2
issue_type: feature
labels:
- vibe-talk
- voice
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, recorded in the private backlog on 2026-10-26 and recovered by the December dropped-directives audit: the default voice for other people should use only landed services. Read-aloud got there and conversation didn't. Wit.ai (`07d76d59`, #552) and the local Kokoro voice (`6c10b4dd`, #561) both shipped, with the device voice behind them, but there's no generic realtime conversation provider in `vibe-talk/src` at `d54e275c88` and no issue for one. The backlog line still says "awaiting owner go + key", which is exactly how it stayed invisible: a decision waiting on the owner needs a number, or nobody can find it to ask about.

As things stand, someone who installs vibe-talk can listen to their channels but can't talk to the voice agent, because conversation depends on a private stack they don't have.

# Design

A conversation provider behind the existing voice interface, speaking a public realtime API with a key the operator supplies, and the private stack becomes one configuration among several rather than the only path. The tools, cache-only reads, transcript, and reconnect behaviour shouldn't change per provider, so anything that only works on one of them is a leak in the interface and worth naming in the design.

This one genuinely needs the owner's go and a key to test against. The issue's first job is to make that ask visible with the cost attached, not to start building.

# Acceptance Criteria

- The owner gets the choice with providers, rough cost per minute, and what each can't do, and his answer is recorded here.
- If he says go: a fresh install with only a supplied key holds a conversation, reads channels through the same tools, and keeps its transcript.
- The private stack keeps working unchanged, proved by the existing voice checks.
