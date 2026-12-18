---
title: 'vibe-talk-residency-timing: reply and read waits under load'
status: closed
priority: 1
issue_type: bug
assignee: vt-snippet030
created_at: 2026-12-18T03:58:53.559643894+00:00
updated_at: 2026-12-18T03:58:53.559643894+00:00
---

# Description

[galaxy vt-snippet030] Residency's chip now counts its arrival, but the walk fails later at reply and read starts, differently each run on a loaded host. That's timing in the walk's waits, not a proven green, and it needs bounded waits where rows land.

[galaxy vt-snippet030] The measured cause wasn't residency trimming. Corrections deferred through a fling replayed +29, +29 and +7452px after the reader reached the foot, inventing 7510px of room; the arrival then measured 7354px past the foot and its count cleared. Deferred corrections clamp now, with a unit regression and repeated lazy walks.
