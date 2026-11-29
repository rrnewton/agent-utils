---
title: 'agentctl-forbidden-cwd-check: detect plugin tool-server processes under a forbidden path after restart'
status: open
priority: 2
issue_type: feature
created_at: 2026-11-29T08:10:00+00:00
updated_at: 2026-11-29T08:10:00+00:00
---

# Description

After restarting a Claude-harness unit, the services refresh/restore/revive paths do not check whether the restart spawned new plugin tool-server processes whose working directory is under the owner's source checkout. A headless restart on 2026-11-29 started such processes in that checkout and it was noticed only by hand. Nothing checks for this failure today.

# Design

- No host-wide process-table scans: the check reads only the restarted unit's own process set (its cgroup's process list, recursively for its subtree, or the PIDs the launch itself spawned) and each of those PIDs' working directory.
- Forbidden paths come from configuration (a profile or host config key); no owner paths are hardcoded in this repository.
- A hit is a failure line in the refresh/restore/revive output and in their exit status.
- At launch, a Claude-harness record without the strict MCP configuration flag prints one warning line (no refusal).
- Tests use fake processes in a throwaway fixture (the process list is injected), never real tool-server processes.

# Acceptance Criteria

- After a restart, a spawned process whose working directory is under a configured forbidden path is reported as a failure, and the command exits non-zero.
- A restart with no such process reports no failure.
- Launching a Claude-harness record without the strict MCP configuration flag prints one warning line and still launches.
- The agentctl test suite passes.

# Notes

Paired with #2558 agentctl-set-launch-args: that issue provides the supported way to add the strict MCP configuration flag this check warns about.
