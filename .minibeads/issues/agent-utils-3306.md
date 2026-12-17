---
title: 'vibe-talk-discord-push-reactions: low-latency reactions from Discord over a push connection'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
- discord
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-27 09:03 ET: "implement push-based reactions that come with low latency from discord to vibe talk… put up a draft PR… and give me a brief." Nothing came of it, and it was never filed. The README at `d54e275c88` still settles the question in its own heading: built-in Discord ingestion is "bounded polling, not a Gateway connection" (`vibe-talk/README.md`, `src/live.rs`). The later Discord gateway work, #764 and #1587, serves agentctl's relay provider rather than vibe-talk ingestion, so neither issue covers this.

Reactions are where polling hurts most. A reaction is a small signal that means "seen, working, done", and one that arrives a poll cycle late reads as no signal at all. Slack got this treatment in December, when push became the normal path and polling became the degraded one; Discord never did.

# Design

A Gateway connection for the Discord channels an instance watches, feeding the same event-sink path pushed Slack records already take, so the page paints a reaction on arrival instead of on the next refresh. Polling stays as the fallback and as the reconciliation that catches whatever a dropped connection missed, with the connection's state visible in the same Settings doctor that now reports push health. Resume and identify handling, intents, and rate limits belong in the design, along with what a user token versus a bot token may legitimately do, since that constrains the whole approach.

The owner asked for a draft PR and a brief, so the first deliverable is the brief with the constraint question answered, and the build follows his reaction to it.

# Acceptance Criteria

- A brief reaches the owner covering the token and intents constraints, the fallback story, and the expected latency.
- If he says go: a Discord reaction appears in vibe-talk without a poll, measured, and a severed Gateway connection shows up as degraded push rather than as silence.
- Reconciliation still finds reactions added while the connection was down, with a test that drops the connection mid-stream.
