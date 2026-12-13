---
title: 'tab-gardening-foreground-runner: prove a supervised agentctl watch on a host without systemd'
status: closed
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-13T22:49:16.627179292+00:00
updated_at: 2026-12-13T22:57:07.517881315+00:00
closed_at: 2026-12-13T22:57:07.517880929+00:00
---

# Description

## Description

`agentctl tabs check` proves tab gardening by probing the systemd keeper
(`agent-watch.service`) or the per-registry tab-hygiene timer pair. A host
with no systemd user manager (a container image, a minimal VM, no
`systemctl` at all) has neither: an operator runs
`agentctl --registry R watch --interval 60` under any supervisor (a shell
restart loop, s6, runit, a container entrypoint) with the `tab_hygiene`
duty on. Gardening works, but `tabs check` can never prove it:

    unproven runner-unproven: the keeper unit cannot be probed: cannot run systemctl: ...
    agentctl tabs check: cannot prove the workspace clean (own workspace w1, runner none)

## Design

A third runner kind, `foreground`: a long-running `agentctl watch` under
any supervisor.

- After each pass with the `tab_hygiene` duty on (not `--once`, not
  `--check-only`, and not when its own cgroup is `agent-watch.service`),
  the watch writes `REGISTRY/tab-hygiene-foreground.json` atomically, mode
  0600, schema `agentctl-tab-hygiene-foreground/v1`: pid, the pid's `/proc`
  start ticks (so a recycled pid cannot pass), boot id, last pass time,
  interval seconds.
- Detection reads the record and the recorded pid's current start ticks
  (a zombie is dead). When the keeper serving this registry and the timer
  are both not active (including when systemctl cannot run), a record
  whose pid is alive with matching start ticks, in this boot, with a last
  pass within max(900 s, 3 x interval) is `on` via `foreground`; a dead,
  recycled, other-boot or stale record is `off` via `foreground`, naming
  why and the fix (restart the supervised watch).
- Exactly one runner: a live foreground watch beside an active keeper or
  timer is `on` with a proven both-runners problem (hygiene-daemon-dead
  violation in `tabs check`) whose fix names stopping one.
- With no record and systemctl unable to run, the unproven row stays, and
  its fix names the foreground option.
- Both editions' `status`/`list` `tab_hygiene` objects judge it alike.

## Acceptance Criteria

- Unit tests: fresh, stale, dead pid, recycled pid, other boot, both
  runners, unknown probe with and without a record.
- CLI test: a live record with no systemctl makes `tabs check --json`
  report runner via `foreground`, state `on`, with no `runner-unproven` row.
- USER_GUIDE "Hosts without systemd" paragraph and watch/tabs help name it.
