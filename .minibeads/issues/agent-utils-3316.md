---
title: 'vibe-talk-push-delivery-banner: no push delivery is a red banner, and degraded polling targets what matters'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
assignee: vt-snippet030
created_at: 2026-12-16T20:56:43.944416754+00:00
updated_at: 2026-12-16T18:16:37-05:00
closed_at: 2026-12-16T18:16:37-05:00
---

# Description

[galaxy vt-snippet030] Owner 217, 218 and the banner ask, via au030-coord. A bridge reply posted at 20:30:10Z reached the cache at 20:31:06.9, lag_ms=56442 source=poller, and the same poll delivered thread replies 186s and 210s old. This instance had no push tail, polled eight channels every two minutes against 20 history calls a minute, and refresh spent 14-15 of those, so all eight channels backed off together.

The Slack stream tailed as a person carries only that person's own messages (73 of 73 in a bounded probe), so bridge replies need each bridge's own event sink. Ours still pointed at the host that went for repair.

Deliver: the server reports delivery honestly for both halves, the page shows a full red banner at the top whenever push isn't live and can't be dismissed into silence, and degraded polling spends its budget on the main channel and the most recent threads while background channels and All refresh back off hard. Push is the only sane way to run this; degraded exists to get it repaired.

# Acceptance Criteria

- Push delivery down stands a full red banner at the top naming which half is missing and how stale messages may be, with no way to dismiss it into silence, and the state is re-read so a repair clears it and a tail that dies later gets named.
- Degraded polling reads the watched channels first and every time and the rest every fourth pass, and refresh keeps half the rate ceiling instead of three quarters.
- A server that never promised push stays quiet.

# Notes

The Description above is the original issue text, recovered from d4aceb238f, and 'created_at' is its own stamp. This file carries a new number because of a lost collision: d4aceb238f (vibe-talk 0.9.0) filed this issue as #3226 and shipped it, then 44049a70ef, a dagrun commit replayed on top, silently replaced .minibeads/issues/agent-utils-3226.md with broker-streaming-telemetry, which 0f8264bab0 had moved to #3226 because #3115 owned its old number. Nothing in the dagrun work meant to delete this issue, but #3226 on main is now the open broker issue, so the banner's record moves here.

Readers following "(#3226 vibe-talk-push-delivery-banner)" in the root CHANGELOG.md (0.9.0, 0.9.1, 0.9.5, 0.9.9) or vibe-talk/CHANGELOG.md want this issue, not the broker one. Shipped in d4aceb238f, e08c7f3a15, f43c012848 and d9ae70a7de, the last three being what the async gate caught. The tail and our sink went live before the first commit, and pushed replies measured 765ms, 1.2s and 4.4s. Settings push status (#3229) and the push doctor with tail watchdog (#3236) are the follow-ons and aren't closed by this.
