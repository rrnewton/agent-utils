---
title: 'agentctl-failed-revive-stoppable: stop retires a dead revive candidate'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T18:30:00+00:00
updated_at: 2026-12-15T18:30:00+00:00
---

# Description

[pluto_preview_int] A Muse session log was lost, so every revive candidate
exited to an idle shell. Stop still refused the incomplete journal, and
abandon-candidate immediately launched another doomed candidate.

Stop should abandon only a launching candidate the existing check proves
dead, keep its evidence, then retire the old generation. Live, unproven
and past-launching journals still refuse.
