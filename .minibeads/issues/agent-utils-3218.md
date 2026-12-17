---
title: 'slack-internal-error-send: Slack failing on its own side is a transient send, not a refusal'
status: closed
priority: 1
issue_type: bug
created_at: 2026-12-15T18:00:00.000000000+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[pluto vt-rel030] Owner, 2026-12-14 about 17:30 ET: "Slack refused: chat.postMessage internal_error."

The logs show the send at 22:30:26Z inside an upstream outage: 137 internal_error answers in the shim between 13:00 and 15:00 PST across history, replies, pins and user reads as well as this one post, with sends succeeding minutes before and after. The 0.5.9 deployed at 21:26 ET (#3215 vibe-talk-slack-live-ingest-outage) fixed the live poller's per-channel waits and does not address this send classification.

The client mapped every unlisted Slack code to a 400 refusal, so internal_error became a refusal card with no retry. Slack's own failures now map to a 503, which the send path already treats as uncertain: it checks upstream for the part before any retry, exactly as it treats a gateway 5xx, so the fix risks no duplicate the 5xx path doesn't already guard.

# Notes

Resolution: landed in 5e231333f0 (vibe-talk 0.5.10), with one refinement in 00bdbdd823.

Slack's own failures — internal_error, request_timeout, service_unavailable, gateway_timeout and unknown_error — map to a transient 503 instead of a 400 refusal, so a send is checked upstream before any retry exactly as the send path already treats a gateway 5xx, and the fix risks no duplicate the 5xx path doesn't already guard. The Rust test holds every listed code as transient and possibly delivered, while a request Slack really refuses stays a refusal.

fatal_error deliberately stays out of the list: it marks a dead continuation, not a send Slack failed on its own side.
