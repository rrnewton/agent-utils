---
title: 'dagrun-step-pid-namespace: optional pid namespace per dagrun step or run so a stray kill cannot leave the scope'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-12T23:17:25+00:00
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

# Notes

Slice 1 (2026-12-12) lands the opt-in mechanism and covers acceptance criteria 1-3: `run --pid-namespaces` only, off by default, each step in its own user+pid+mount namespace behind a dagrun PID 1 that reaps adoptees and cleans up leftovers, with a fail-closed preflight before any node starts (no quiet degrade to host processes); the reported pid is the wrapper's host pid, and a per-step `pid_namespace_opt_out_reason` is reported on stderr and in the journal; the user guide documents the single-id uid/gid map and overflow id, denied setgroups, shared `/tmp`/filesystem/network/IPC, PID 1 signals, 128+n, user-manager and setuid limits, and accident-not-security scope. Both editions, with a cross differential whose live check is a listed `pid-namespace` skip when both engines refuse an unavailable host; only the hosted cross and nightly lanes allow that skip, locally it stays required (such a run ends `INCOMPLETE` until a caller declares it), and a probe timeout is a no-result failure on every lane, never a skip.

This issue stays open for slice 2, acceptance criterion 4: default on for test and validate runs, with a test covering that default. Slice 1 changes no validation DAG and no default.

Custody check (2026-12-18): slice 1 has landed. The rebased copy at
3a1839c182 is an ancestor of origin/main, and main carries
`--pid-namespaces` in both dagrun editions, with tests and guides. A
scratch note that called it unlanded had judged it against the stale
github/main ref, which sits hundreds of commits behind origin/main.
Slice 2 is the remaining work, and `scripts/validate.py` doesn't pass
the flag yet.

Slice 2 still needs these decisions written down before it's staffed:

1. Where the default lives. `scripts/validate.py` builds the dagrun
   command in one place (`dagrun_command`, with
   `VALIDATE_DAGRUN_FLAGS` appended), so validate could pass the
   flag itself, but "test runs" beyond validate need naming before
   dagrun changes its own default for every caller.
2. What a host without namespaces does. The flag hard-fails the run
   today, which is right for an explicit request and probably wrong
   for a default, unless validate is meant to refuse on such hosts.
   A reported degrade has to be visible in the journal and the
   summary, or the confinement becomes a claim again.
3. Which steps opt out. Nobody has inventoried steps that need host
   pids, `systemctl --user`, Herdr, or nested dagrun scopes, and the
   gate-exclusive and live-scope steps are the obvious candidates.
   That inventory, with a reason per step, is the bulk of slice 2.
4. The escape hatch and its test. An environment or flag override
   for debugging, plus a test that the default is on, which the
   acceptance asks for directly.
