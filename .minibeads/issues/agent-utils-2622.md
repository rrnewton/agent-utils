---
title: 'agentctl-unit-names-collide-across-registries: headless, restore and watch unit names carry no registry key, so two teams on one host overwrite each other''s units'
status: open
priority: 1
issue_type: bug
assignee: unassigned
labels:
- agentctl
- safety
created_at: 2026-11-30T20:23:00-05:00
updated_at: 2026-11-30T20:23:00-05:00
---

# Description

Safety. agentctl's systemd unit names do not include the registry:
- a headless agent's unit is `agentctl-headless-<name>.service` (`units.rs`, about line 199). Headless start writes it with `force: true` (`subagents/headless.rs`, about line 587);
- the restore and watch units are `agent-restore` and `agent-watch` (`units.rs`, about lines 83-90).

Two teams on one host, each with an agent of the same name (for example both have a `coordinator`), therefore write the same unit file. The second team's start overwrites the first team's unit, and from then on the first team's agent is supervised by a unit that runs the other team's registry.

Found in coordb's read-only study of team restore (github/main 6c1ddbb1f).

# Design

- Put a registry key in the unit names, for example `agentctl-headless-<key6>-<name>.service`, as tab hygiene already does. Do the same for the restore and watch units.
- Accept the old names as aliases while existing units migrate.
- Refuse to overwrite a unit whose ExecStart names a different `--registry`. Say so by name, and never use `force` over another registry's unit.

# Acceptance Criteria

- A test: two registries with an agent of the same name get two distinct unit files, and starting one never touches the other.
- Writing over a unit that names another registry is refused with a message naming both registries.
- Existing units under the old names keep working until migrated, and a migration path is documented.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from coordb's read-only study; the number is from coordb. Unassigned. Related: #2621.
