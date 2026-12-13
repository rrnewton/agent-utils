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
updated_at: 2026-12-13T14:13:47+00:00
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
- Writing over a unit that names another registry is refused with a message naming both registries. Done 2026-12-13 for provable direct forms only, in the refusal slice below; the unproven forms it names remain.
- Existing units under the old names keep working until migrated, and a migration path is documented.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from coordb's read-only study; the number is from coordb. Unassigned. Related: #2621.

Refusal slice, 2026-12-13 (agentctl 0.3.3): the shared unit writer in
`units.rs` now refuses, in the preflight that classifies every file
before writing any, to replace a unit whose contents provably name a
different registry than the new contents name, and a file that exists
but could not be read (non-UTF-8, unreadable) instead of treating
either as "write it". `--force` overrides neither, a dry run refuses
the same way, and none of the set in that call is written, so the
restore/watch and service/timer sets stay whole. The refusal names
the unit path and both registries and gives the honest next step,
never "rerun with --force". Provable means only the direct shape
every registry template renders, read with the services unit parser:
one effective `ExecStart` whose second word is `--registry` or
`--registry=VALUE`, no second `--registry` word, and an absolute
value once `%%` is undone, with no lone `%` specifier and no `$`
(quoted words, a continuation, an `ExecStart=` reset, and a failure
prefix still count; registries compare by the services identity,
canonicalised where the directory exists and lexically normalised
else, so a symlinked spelling is the same registry). Contents compare to
contents, not to the install registry, so a scheduled command that
directly names a registry is guarded and a file naming none
(herdr-server, restore-teams, a drop-in, a timer) keeps the ordinary
conflict rule. The automatic headless start no longer bypasses this:
`launch_wrapper_systemd` writes through the same writer, with its
atomic rename, before the unchanged `daemon-reload` and
`enable --now` (that cost is #2693
agentctl-headless-launch-daemon-reload), so a same-named start in a
second registry is refused instead of overwriting and starting the
first team's rendered unit. Tests in `units.rs` cover the headless
refusal with force, without it, and on a dry run, the whole-set watch
refusal, the same registry conflicting and then written (symlink and
`%` path included), the provable and unproven forms, and a non-UTF-8
unit keeping its bytes; the existing hand-edited force test is unchanged.

This does not close the issue. What remains:

- Per-registry names for the headless, bridge, restore and watch
  units, old names accepted while existing units migrate, and a
  documented migration: two teams still cannot both own
  `agent-watch.service` or a same-named headless agent, only the
  second is now refused by name. Renaming needs its own design,
  because `agentctl-headless-<name>` is also hardcoded in
  `restore.rs` and `subagents/headless.rs`, parsed in
  `subagents/headless/takeover.rs`, named in help and the guide, and
  may sit in hand-written `restore.json` unit lists, and creating a
  keyed unit while the old enabled one exists can run two wrappers
  for one queue. See also #2621
  team-restore-headless-and-discovered-units.
- Unproven forms can still be force-overwritten: a hand-wrapped or
  `sh -c` command, a specifier or `$` path, a legacy or hand-written
  order with `--registry` later or twice, several effective
  `ExecStart` lines, an `@` prefix (its second word is argv[0]), and
  a scheduled pair whose command names no registry. Drop-ins are not
  read; the file about to be replaced is the evidence, and services
  refresh leaves the rendered base file this guard reads.
- Sequential, not concurrent: preflight-then-write with a fixed
  temporary name means two installers racing on an absent unit, or a
  file replaced between the preflight and the rename, can still
  clobber. An install lock in the destination is the residual.
- A refusal is not "nothing changed" outside the unit set in that
  call: a refused headless start has already saved its record and
  queued its brief, exactly as for any `systemctl` failure today
  (the other unit is untouched and nothing is reloaded or enabled);
  `install-units` writes repeated `--bridge` names one call at a
  time, so an earlier bridge can be written before a later refusal;
  and `tabs enable` clears the other runner before it installs. A
  relative systemd user directory (a relative `XDG_CONFIG_HOME` or
  `HOME`) is now refused by the shared writer, naming the
  destination, instead of being written where the manager does not
  look.
