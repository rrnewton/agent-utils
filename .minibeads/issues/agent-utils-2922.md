---
title: 'dagrun-step-pid-namespace: optional pid namespace per dagrun step or run so a stray kill cannot leave the scope'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-08T12:55:00+00:00
---

# Description

Requested 2026-12-07, from GitHub #379, with background in GitHub #378. Area: wrkslots containment and box work, with #2889 agentctl-lanes-in-wrkslots-box-by-default.

Add an optional pid namespace per dagrun step or run, so a stray kill cannot leave the scope. The proposed mechanism is a wrapper prefix inside dagrun's scope: `unshare --user --map-current-user --pid --fork --mount-proc --kill-child`.

Scope points to cover:

- pid-1 semantics inside the namespace;
- host pids shown in status and logs, so processes stay identifiable from outside;
- a reported per-step opt-out, for steps that must reach outside the namespace (for example herdr or `systemctl --user`); the opt-out is reported, not silent;
- user-namespace side effects documented, including the uid map and whether `/tmp` is shared or private;
- default on for test and validate runs.

Related, not duplicates: #1300 team-pid-namespaces (team liveness scans, P3), #2918 agent-utils-tests-signal-only-proven-spawn, #2889 agentctl-lanes-in-wrkslots-box-by-default.

# Acceptance Criteria

- A test covers the named behaviour: a dagrun step or run can run in a pid namespace, and a stray kill cannot leave the scope.
- A test covers pid-1 semantics, host pids in status and logs, and the reported per-step opt-out.
- User-namespace side effects are documented, including the uid map and shared versus private `/tmp`.
- The pid namespace is default on for test and validate runs, and a test covers that default.
