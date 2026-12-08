---
title: 'agentctl-headless-console-duplicate-tabs: stop duplicate console tabs for headless leads and fix the footer busy heuristic'
status: open
priority: 2
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-08T12:55:00+00:00
---

# Description

Reported 2026-12-07, from a consuming registry on one host. Area: agentctl daemons and tabs, with #2882 agentctl-restore-replaces-dead-named-tabs, #2924 agentctl-live-effort-switch-verified, and #2925 agentctl-composer-detect-recap-block.

Duplicate console tabs: a headless lead (the harness runs headless, not in a pane) keeps getting a second console tab created beside its real console tab. Two duplicates were closed by hand the same evening; both mirrored the console. `agentctl doctor` shows the lead pane-missing (record `pane_id` null) and a label collision for the two tabs, and the watcher also reports "restore report for this boot is incomplete". Suspect, unproven: a watcher or restore pass sees no registered pane for the headless lead and opens a new console tab each pass.

Fix: the headless record carries its console pane, or the watcher and restore never open a console when a same-label tab already exists.

Data point the same evening: `agentctl tabs --dry-run` on that registry proposes `CreateViewer` for the headless lead (it too believes the lead has no viewer, despite the live console tab) plus a `CloseTab` for an orphan tab. Neither was applied. This fits the null `pane_id` theory: the viewer and console tab is not linked to the headless record.

Also, reported the same day: the watcher's "working, or idle while its screen shows work running" alert fires hourly on an idle Claude pane whose footer shows the Claude Code UI's `← 2 agents` item. That item is not anything the lane started; the lane has no subagents and no open shells. The busy heuristic should not treat that footer item as running work.

# Acceptance Criteria

- A test with a headless record plus an existing console tab covers the named behaviour: no duplicate console tab is created.
- A test covers the dry-run proposal: `agentctl tabs --dry-run` does not propose `CreateViewer` for a headless lead whose console tab already exists.
- A test covers the footer agents busy heuristic: the footer's `← 2 agents` item alone does not count as running work, so an idle pane draws no hourly busy alert.
