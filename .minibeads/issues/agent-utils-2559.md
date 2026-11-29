---
title: 'agentctl-liveness-disagreement: status and retire-stale-registration disagree on liveness'
status: open
priority: 2
issue_type: bug
created_at: 2026-11-29T08:10:00+00:00
updated_at: 2026-11-29T08:10:00+00:00
---

# Description

Records say running with no live agent (status reports the agent not found) while retiring the stale registration refuses with "registration still matches its live pane": two liveness checks disagree. On another team's registry on 2026-11-29 there were 8 such records, and the watcher re-flags them. Evidence for one record: the status probe reports the agent not found while its pane still exists, so the retire path sees the pane live and refuses. The likely cause is that the terminal multiplexer's agent label was lost while the pane lived (compare restart name loss).

# Design

- To be designed: reconcile needs a path for "pane alive, agent label gone".

# Acceptance Criteria

- A record whose pane is alive but whose agent label is gone can be retired or reconciled without manual record edits.
- Status and the retire path agree on liveness for the same record.

# Notes

Unassigned.
