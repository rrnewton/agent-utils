---
name: strict-disk-usage
description: Put a dev server into strict nested-image disk encapsulation and prove it stays there. Use when someone says ensure we're in strict disk usage mode, asks for disk compliance status, or plans storage migration for agent teams.
---

# Strict disk usage

Old folders have unknown provenance, so folder census can't carry the signal.
Live process trees, open files, mount state, and background I/O do. This skill
therefore pairs every rule with a check, and nobody claims compliance from prose.

Run the checker first and after every change:

```sh
python3 scripts/check.py --team team-a=$HOME/work/team-a \
  --team team-b=$HOME/work/team-b --io 30
```

It prints, per team, compliant, partial with named gaps, or not started, plus
the image mounts it proved, the Eden count, agents working outside slots, and
an I/O sample. The checker reads each team's configuration the way wrkslots
reads it for the keys it judges, so a configured `worktrees_dir`, a flat or
direct layout, and a `.wrkslots.local.yml` that scopes the image to another
machine all count. A missing or symlinked slots or control directory is a
named gap, and so is a slot that's a symlink, because a link's writes land
wherever it points rather than in the image.
A report always exits 0 however many gaps it names, because the checker
reports rather than enforces and its scheduled callers judge the JSON;
`--json` names that same document explicitly. A line it can't read exits 2
with one JSON error document, and anything it can't check -- a FIFO where a
config belongs, a missing systemctl, an incomplete I/O sample -- becomes a
named gap instead of a crash, since a crashed check looks like one nobody
scheduled. `check.py --help` names every option, its bounds and the exit
codes.

## Goal state

- Each project has its own worktrees image. Slots are subvolumes bound at their
  old paths, while the registry and image file stay outside, since a registry
  inside an unmounted image can't be read to fix the mount.
- Agents run in mount-namespace slots only. A lane writes its slot plus blessed
  outputs, and launch refuses a random working directory by name. Coordinators
  aren't slot lanes and keep their own exemption.
- Target directories, buck-out, and the shared kache store live together in a
  build cache image with reflinks. Podman gets its own image, farmd gets limited
  state for inputs and outputs, and job work stays in its governed image.
- Critical dev servers don't host large monorepo or Eden checkouts. That work runs elsewhere
  or another devserver.
- Services are persistent units ordered after storage mounts. Transient units
  vanish at reboot while unwanted persistent ones return, so boot behaviour gets
  decided on purpose.

## Migration

Salvage always comes first, with read-back on another machine where another team
owns the paths. Destructive work needs per-path words before the act, and every
destructive step needs a dry run listing exact paths, checked against the worded
list, before the first delete. The script must refuse when its candidate count or
any candidate prefix doesn't match the approved list. One host learned that the
expensive way when an unscoped subvolume listing deleted paths outside the worded
targets.

Check acceptance before conversion, finish one slot before the next, and never
terminate a copy in flight. Grace periods are dates, not moods. Rollback stays
per slot until originals are reclaimed, and reclaiming them is its own approval.

## Checking protocols

- Config, profiles, and units: image sections scoped to the host through the
  tracked file and its local override alike, the loop backing proved to be
  the configured image, build cache on an image, lane profiles boxed, and
  the services it can see persistent rather than transient. Whether those
  units are enabled, or ordered after the storage mounts, isn't proved here,
  so nobody should claim it from this report.
- Live fleet: process trees and open files outside designated areas name the
  lanes that drifted, whatever their folders claim.
- Background I/O: sample device and cgroup counters, then warn when writes land
  directly on home instead of loop images. Violations reach the coordinator like
  other health issues, through tick-hub or the watcher.

Schedule it through tick-hub rather than a private timer:
`checks: [{use: disk-nested-images, checker: ..., teams: {...}}]`, with
`tick-hub catalog` naming the rest of the host checks. The check reports
gaps as a note, because the limits below don't support an alarm.

See [wrkslots](../wrkslots/SKILL.md) for slot lifecycle and
[agentctl](../agentctl/SKILL.md) for launch profiles and services.

### What "ensure strict disk usage mode" does, step by step

1. Run the checker and name every gap before changing anything. A team that
   can't show its gaps isn't ready to migrate.
2. Salvage code and evidence first, verified on another machine where another
   team owns the paths. Nothing destructive runs on a same-machine read-back
   alone when the owner asked for more.
3. Create images and persistent mount units, ordered before restore, then prove
   a fresh mount from each unit alone.
4. Turn on launch enforcement before migrating lanes, with build caches already
   pointing at the image. Boxing lanes while caches still resolve to a scratch
   folder just blesses the scratch folder.
5. Migrate stopped slots one at a time, acceptance before conversion, originals
   kept, each slot finished before the next. Running lanes and refused owners
   stay named rather than forced.
6. Re-run the checker, sample I/O, and hand the coordinator compliant, partial
   with named gaps, or not started per team. Grace periods carry dates and an
   owner, and an expired grace period is a gap like any other.

### Enforcement limits worth stating

Coordinators aren't slot lanes, so their profiles keep an exemption and the
checker doesn't count them. A `write_sandbox` profile counts as boxed only
when agentctl would give it a view on this project's configured isolation
(#3490 writable-set-confinement): a configured cgroup coerces Muse to
userns and refuses a form with no view, while a spelled cgroup is a named
limits-only exception the report keeps separate. Headless lanes take slots
since #3328, with Muse in the full view and Claude, Codex and Pi in cgroup,
so their profiles say so explicitly. Claude and Codex panes need the root
helper, and that helper must trust the configured build cache root before
their profiles turn on. Watcher integration, including scheduled I/O
sampling and violation delivery, is #3330.

### How violations reach the coordinator

The watcher or tick-hub runs the checker on a schedule and sends named gaps to
the team coordinator, the same way other health issues arrive. A violation names
the team, the path or process, and the check that found it. Silent logs don't
count, because drift is exactly what nobody reads logs for.

Two I/O limits matter before anyone acts on a warning. Deleted cgroup scopes
still vanish from a two-sample check, because a missing second counter falls
back to the first and gives zero delta; sampling more often and keeping the
last-seen counter per scope fixes it. Direct md0 writes also include loop
writeback, so the warning is a prompt to look at the top leaves, never proof
that a build ran outside an image.
