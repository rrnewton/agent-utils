---
title: 'team-pinned-agentctl: deploy each team from its submodule pin'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-16T01:09:32+00:00
updated_at: 2026-12-16T01:09:32+00:00
---

# Description

[pluto_preview_int] A team should run the agentctl its harness repository
pins, and the host shouldn't have a global agentctl that can override that
choice. Today snapshots are exact and health-checked, but turnover discovers
every registry on the host, builds mirror `main`, refreshes changed units
across teams and host-conditioned restore units, and moves
`~/.local/bin/agentctl` last. CLI tools, wrkslots, tick delivery, and
cross-team drains can each come from a different commit.

The number was checked free below the 3200 block against current `main`,
local branches, and worktrees before this lane started. Assembly may still
renumber it beside parallel lanes.

# Design

## The first slice, in this change

`agentctl services team-pin` is the bounded deployer, and the committed
gitlink is the only version it accepts. There's no revision flag, because a
rollback is a committed gitlink revert deployed the same way.

- The command proves the gitlink from the superproject's `HEAD` tree, refuses
  a staged or dirty pin move, and proves the object source holds that full
  commit. A bare mirror may supply the objects; it never chooses what runs,
  and an uninitialised submodule directory can't pass as the repository
  around it. The proof can't be configured away: replace refs are off,
  inherited `GIT_*` variables are removed, and submodule ignore settings
  are overridden. `--registry` must name the team, since the bare default
  is refused.
- Status is a census that writes nothing of its own and still runs each
  binary's `--version`. `--declare` writes ownership only, `--build` builds
  or reuses the exact snapshot with its files, hashes, `--version`, and
  plugin home proved, and `--apply` builds first, re-proves the pin, the
  marker, and the snapshot under the refresh lock, refreshes only this
  registry's units on this host, censuses again, and flips
  `ROOT/teams/KEY/current` last. Snapshots stay shared by commit, while
  `current`, `previous`, and deploy records are team-owned. "On the pin"
  judges the running process as well as the definition, so a crash between
  a link swap and its restart restarts next time instead of reading current
  forever, and a bridge whose process still carries the old plugin home
  behind a current definition restarts too; turnover judges active daemons
  the same way. An unproved plugin home blocks a current claim by name,
  while a move that's already due sets `AGENTCTL_HOME` and proves the new
  process; an unreadable environment behind a definition that names a
  home still fails refresh's preflight.
- Ownership is `REGISTRY/team-pin.json`, written before any unit moves.
  Turnover reads the marker in planning and in its fresh per-unit check, so a
  turnover that was already planned still skips the registry. The marker
  isn't `turnover.pin`, because that file also holds watch unit repair. A
  turnover binary older than this command doesn't know the marker, so the
  migration moves that executor first or disables its timer. Direct
  `services refresh` refuses a marked registry, so it isn't a way around
  the pin, and ownership is re-proved under the lock, so a marker declared
  or a snapshot pruned during a build stops the run.
- Scope honours `ConditionHost=` and `AssertHost=`, unknown and unreadable
  candidates included. Discovery is host-wide because the installed
  `restore-teams` unit names no registry: its teams are proved from its
  teams file, a unit listing this team never moves for one team, turnover
  holds it under any listed team's marker, and an unprovable file blocks by
  name. Inactive or unreadable units, a helper the snapshots don't own, and other
  agentctl units naming the registry block an apply by name until
  `--allow-uncovered UNIT` names each one. Refresh keeps its backups, health
  checks, stop on failure, and automatic rollback; a needs-reload or
  busy-headless skip leaves `current` where it was.
- Prune keeps every team's `current` and `previous` snapshots and blocks on
  team state it can't read, a malformed marker beside a unit that maps to no
  snapshot and a dangling team link included. Team links and an unwritable
  team directory block an apply before units move, and a final census that
  fails after units moved or a failed flip keeps its report and record. The
  global binary isn't touched by any mode.

Two residuals are deliberate rather than silent. The census is a snapshot in
time, and the refresh lock excludes refreshes rather than unit installs or
hand edits, so the re-census before the flip names a unit installed
mid-apply; nothing can stop an install just after that census, and the next
run names it. A detached or unpushed superproject head still deploys its
committed gitlink, and the timer never updates the checkout, because
publishing the pin and fast-forwarding a dedicated deploy checkout are the
team's workflow, which the guide states plainly. A primary checkout can go stale while the slots beside
it stay fresh, so the route requires keeping the primary current or naming a
different explicit pin source; a clean proof of an old gitlink is still an
old decision.

The services guide carries the migration, frequent pin bumps, the team timer,
and rollback. A first deploy should use the commit the team already runs, so
ownership changes before behaviour does. The global link stays while scripts,
timers, and running agents move.

## What remains

Snapshot v2 should carry the tools a team uses together: chat plugins beyond
Slack, agent-teams, tick-hub, herdr-run, dagrun, and Python-primary wrkslots
source with a stable launcher, each reporting its commit. Until then the
census names those tools uncovered.

The outbound helper needed a follow-up before any window could use the
first slice, and the window waits for it to land. The census accepted the
team's `current` link in `bridge.json` and the guide told operators to
point it there once, but the bridge seals its helper at startup and refuses
a path with a symlink in it, so that bridge read converged and couldn't
restart; `current` flips after the restart in any case. Only the pinned
snapshot's canonical file counts now, and the apply moves a helper the
snapshots own inside the bridge's own transaction, with skips writing
nothing and failures restoring a real old helper before the old unit
starts. Digest-pinned gap or boundary authority blocks the move, a warm
worker is named outside the pin, and prune keeps the snapshot a helper
names. No live bridge has taken this path yet.

Unit names need a registry key, and base units should own their arguments and
team link. Refresh drop-ins shouldn't keep copying an effective `ExecStart`,
because later argument edits become invisible. The team CLI should refuse
another registry by default, new agents need the team PATH through
`launch_env`, and agent-teams must drain a destination registry with that
destination's binary and no PATH or home-directory fallback. Restore-teams
needs the same per-registry binary, or teams need separate restore units.

A bumper, a caller census, registry-keyed unit installation, candidate
compatibility checks before units move, and removing the global links after a
census proves no caller needs them all remain here. Farmd and vibe-talk stay
outside the agentctl pin until somebody decides their host shape, and status
reports them uncovered rather than staying silent.

# Acceptance Criteria

- Two teams on one host can run different pins. Deploying one leaves the
  other's units, links, CLI, and refresh records unchanged, and a unit
  conditioned for another host isn't moved. The first slice tests this
  boundary against a fake manager; a live host still needs its own census.
- A failed or skipped unit leaves `current` on the old commit and names what
  already moved. Rollback deploys a committed pin revert through the same
  checks. A registry migration that blocks downgrade still needs naming
  before anything moves.
- Bridges, watchers, restore, and headless wrappers converge to the pin or
  block by name. Tab hygiene, shepherd, tick, wrkslots, and the rest of the
  toolset converge when snapshot v2 lands.
- A fresh agent finds the team agentctl first, and that CLI refuses another
  team's registry by default. This remains.
- No unit, script, timer, or cross-team drain needs `~/.local/bin/agentctl` or
  `~/bin/agentctl`. Removing both links doesn't break bridge health, queue
  delivery, a watcher pass, a restore dry run, or a tick preview. This
  remains, after the caller census.
- Prune keeps every team's current and previous snapshots and blocks when it
  can't read team state.

# Notes

Existing `turnover.pin` files mean "don't touch this unit or registry." They
aren't version pins, and the help keeps those ideas separate. Changed-path
tests may inform a pin bumper, but they shouldn't leave a team permanently
close to its pin rather than on it.

The team that develops agent-utils needs a separate tools submodule. Its
development primary and slots shouldn't become the deploy checkout.
