---
title: 'vibe-talk-push-delivery-banner: no push delivery is a red banner, and degraded polling targets what matters'
status: open
priority: 0
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-16T20:56:43.944416754+00:00
updated_at: 2026-12-16T20:56:43.944416754+00:00
---

# Description

[galaxy vt-snippet030] Owner 217, 218 and the banner ask, via au030-coord. A bridge reply posted at 20:30:10Z reached the cache at 20:31:06.9, lag_ms=56442 source=poller, and the same poll delivered thread replies 186s and 210s old. This instance had no push tail, polled eight channels every two minutes against 20 history calls a minute, and refresh spent 14-15 of those, so all eight channels backed off together.

The Slack stream tailed as a person carries only that person's own messages (73 of 73 in a bounded probe), so bridge replies need each bridge's own event sink. Ours still pointed at the host that went for repair.

Deliver: the server reports delivery honestly for both halves, the page shows a full red banner at the top whenever push isn't live and can't be dismissed into silence, and degraded polling spends its budget on the main channel and the most recent threads while background channels and All refresh back off hard. Push is the only sane way to run this; degraded exists to get it repaired.
