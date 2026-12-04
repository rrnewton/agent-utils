---
title: 'agentctl-headless-launch-daemon-reload: a headless start or takeover runs a user-manager daemon-reload'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- headless
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

`launch_wrapper_systemd` in `subagents/headless.rs` writes `agentctl-headless-NAME.service` and then runs `systemctl --user daemon-reload` followed by `enable --now`. It does so on every non-detached headless start, and on takeover or turnover of an agent that has a unit installed.

A daemon-reload makes the user manager re-read every unit. The host's operators have ruled reloads out while other teams' metered transient units run. Two reloads investigated on 2026-12-01 did not come from this path, but this path can issue one on any headless start.

# Design

- A new unit name needs no reload: start it without one (a transient unit, or a start path that does not reload).
- A changed existing unit refuses to reload while transient user units are running. The refusal names the unit and says what to do; with none running, the reload may go ahead.
- Detached starts are unchanged.

# Acceptance Criteria

- A headless start of a new agent issues no `daemon-reload`, shown by a test whose stand-in `systemctl` records every call.
- A takeover or turnover whose unit file changed refuses to reload while a transient unit runs, with a named refusal, and reloads when none runs.
- The existing headless start, stop and turnover tests pass unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed.
