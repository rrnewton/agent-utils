---
title: 'machine-agentctl-probe: the machine fixture lends the cloud the host agentctl'
status: closed
priority: 0
issue_type: bug
assignee: mu-orphan
labels:
- agent-teams
created_at: 2026-12-29T00:00:00+00:00
updated_at: 2026-12-29T00:00:00+00:00
---

# Description

[galaxy-preview] The #3492 orphan-restart-journal gate, its rescue and the
exact base all failed `whatever_does_not_fit_stops_before_any_change` the
same way: removing the cloud's `~/.local/bin/agentctl` still let
`machine add --apply` connect both ways and exit 0 where the test expects
a refusal at exit 2. The product isn't wrong here. The remote look asks
`command -v agentctl` before it looks under the home directory, and the
fake `ssh` changed `HOME` without changing `PATH`, so the gate host's own
agentctl answered for a machine that shouldn't have had one.

The fixture therefore gives the machine its own path, its per-user bin
directory beside the system ones, with none of the host's per-user
directories in it. A machine with an agentctl on its path still
qualifies, as it should, and a machine with neither refuses before
anything changes. A system-installed `/usr/bin/agentctl` would still
answer for the cloud, which is the named residual rather than a hermetic
system bin nobody needs. The fixture also plants a host agentctl first
on the home path, so the test pins itself on a clean host too instead
of only failing where the gate runs.

Closed by the commit that carries this file.
