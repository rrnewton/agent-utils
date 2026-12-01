---
title: 'team-restore-headless-and-discovered-units: restore never brings back a dead headless coordinator, and team units come only from a hand-written list'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- restore
created_at: 2026-11-30T20:23:00-05:00
updated_at: 2026-11-30T20:23:00-05:00
---

# Description

A read-only study of team restore against a headless coordinator (github/main 6c1ddbb1f) found two gaps. The owner raised them via the lead coordinator.

1. Restore never starts or verifies a dead headless coordinator's wrapper unit.
   - `recover_agent` calls the interactive `revive`. For a dead wrapper, `revive_proof` requires an owned pane, and a headless record has none (`pane_id: None`), so the coordinator row is "refused".
   - Restore never runs `run-headless` and never starts the wrapper's unit. A test asserts that it doesn't. For headless agents it only recreates the viewer tab and probes `agentctl-headless-<name>.service` by naming convention, to report a stale snapshot.
   - A refused coordinator makes the report incomplete, so the run exits 75. The boot unit retries 60 s later, at most 5 times, and gives up.
   - A headless unit that is not enabled, or was transient (`systemd-run`; gone after a reboot or a user-manager restart), therefore never comes back.
2. Restore, watch, `team verify` and `team act` take a team's units only from the hand-written `restore.json` `units` list.
   - `team act start-unit` refuses any other unit ("unit is not configured for this team").
   - Discovery exists only in `services`: it matches units whose ExecStart runs agentctl with the same `--registry` and one of `chat run`, `watch-agents` or `run-headless NAME`. Restore and the team commands do not use it.
   - No ordering is declared between the restore unit and the wrapper units.
   - The team-restore skill names a team's units as "chat bridge, watcher" and does not mention headless coordinators.

# Design

1. Headless revive in `recover_agent`. For a dead headless record, start its supervisor: `reset-failed` plus `start` of its unit, or the detached launch when it has no unit. Prove it alive with the control socket's `status`, and report `revived` with `via: unit|detached`. Keep the coordinator first.
2. Record the supervisor. `run-headless` writes the unit it runs under (from its cgroup) into the record as `headless.unit`. Restore uses that, and falls back to the naming convention.
3. Discover units in restore, watch, `team verify` and `team act`: `services::discover(registry)` (bridges, watchers, wrappers) combined with `restore.json` `units`. `units` then holds only non-agentctl extras, plus an exclude or pin list. Report `units_source`.
4. Survive a reboot. `services list`, `team verify` and the manifest flag team services that are transient or not enabled, and print the fix. A `services persist UNIT` rewrites a transient unit as an enabled unit file, keeping its ExecStart, environment and working directory.
5. Document the headless coordinator in the team-restore skill and the recovery doc.
Unit names that carry the registry are #2622.

# Acceptance Criteria

- A test: a registry whose headless coordinator's wrapper is dead is restored to running, proved by the control socket's `status`, with the row saying how.
- Restore, watch, `team verify` and `team act` find a team's bridge, watcher and wrapper units with an empty `restore.json` `units`, and report where the list came from.
- A transient or not-enabled team service is flagged, with its fix, in `services list` and `team verify`.
- The team-restore skill describes headless coordinators.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the owner's request via the lead coordinator and coordb's read-only study; the number is from coordb. Unassigned. Related: #2622, #1879 (headless start writes the unit).
