---
title: 'broker-streaming-telemetry: measure central transfers first'
status: open
priority: 2
issue_type: feature
labels: [dagrun, farmd]
created_at: 2026-12-16T18:00:00Z
updated_at: 2026-12-17T20:30:00+00:00
---
# Description
Chunked streaming through the central broker is a later optimization.
Telemetry must first record broker versus direct transfer share, bytes and
latency per route. Implement chunked streaming only when broker bytes or
latency dominate recorded transfers.

# Notes

Citation correction, checked at d54e275c88: this issue is broker-streaming-telemetry, and it stays open and unbuilt. Citations to #3226 in vibe-talk commits, changelog lines and code comments mean something else entirely, so don't close this on their evidence.

What happened: d4aceb238f created this file as vibe-talk-push-delivery-banner and shipped the red push banner under that number. 44049a70ef then rewrote the same file into this broker issue, because #3115 owned the number the broker work had been using, and neither lane saw the other's claim. The banner's issue text survives only in git history at d4aceb238f, and it needs a number of its own.

This issue's own work hasn't started. There's no telemetry recording broker versus direct transfer share, bytes and latency per route; the declared data sizes in 44049a70ef and 0f8264bab0 are the neighbours, and their commit says broker telemetry was recorded for later. Chunked streaming stays conditional on that telemetry showing broker bytes or latency dominating.
