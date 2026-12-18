---
title: 'vibe-talk-residency-timing: reply and read waits under load'
status: open
priority: 1
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-18T03:58:53.559643894+00:00
updated_at: 2026-12-18T03:58:53.559643894+00:00
---

# Description

[galaxy vt-snippet030] Residency's chip now counts its arrival, but the walk fails later at reply and read starts, differently each run on a loaded host. That's timing in the walk's waits, not a proven green, and it needs bounded waits where rows land.
