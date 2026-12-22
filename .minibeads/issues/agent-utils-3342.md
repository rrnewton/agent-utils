---
title: 'remote-worktrees-home: visiting agents get a slot on the host they land on'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
- agentctl
created_at: 2026-12-20T05:37:23.605465243+00:00
updated_at: 2026-12-20T05:37:23.605465243+00:00
---

# Description

[galaxy-preview ephemeral030] A cloud agent gets a session and no place to work. `start_cloud` passes a workspace string, records every slot field as None, and runs nothing on the node, while the strict gate (#3333) exempts cloud by name because cloud returns before it.

Every host that accepts visiting agents should get one `~/remote-worktrees/` home holding the registry, source repositories cloned once and shared, one image for every slot, and the centralized build image. `create` can't clone a repository a host has never seen today, and it needs a live coordinator, so this depends on #3334 spawn-trampoline for authority on a host with no team of ours running. The receipt and the handoff travel home before teardown is authorized, and a cloud profile names a slot request rather than a workspace. The harness support matrix needs its cells in the same change.
