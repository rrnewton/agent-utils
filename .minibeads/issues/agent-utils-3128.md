---
title: 'direct-report-cap-guidance: cap warnings and refusals name the sub-coordinator split and the wide lane that fit'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-16T18:53:58Z
updated_at: 2026-12-16T18:53:58Z
---

# Description

[galaxy_preview_int] The direct-report cap (#3015
agentctl-direct-report-cap, counting amended by #3103
direct-report-unowned) refuses a full coordinator without naming the one
command that can fix the shape. Its refusal printed a `stop` command, a
`delegate --to SUB` command with the first one or two reports, and the
setting to change. Delegate needs a live, sendable target that already
exists, which is exactly what a full coordinator often has not got, and a
plain start of that sub-coordinator refuses for the same reason. The exit
#3015 built for this case, `start SUB --takes-reports A,B,C`, appeared in
the guide, the skills, and `--help`, but never in the refusal a coordinator
actually reads under load. The warning at 6 said only "plan a
sub-coordinator split before the cap forces one", with no command at all.

The subset was wrong as well as incomplete. A `--takes-reports` start adds
the sub-coordinator to the manager it relieves, so taking two of twelve
reports at a cap of 8 leaves the source at eleven and refuses again, and
taking two of nine returns the manager to exactly the cap, where the
refused start still cannot run. Guidance that the cap itself would refuse
teaches coordinators to raise the setting instead.

The same audit found that the cap can count none of a coordinator's real
span. That half is recorded here and not fixed here, because the counting
rule is a deliberate decision in #3103 and reversing it would charge one
team for another team's lanes in a shared registry.

## The leak, measured

Only running or starting records with a resolved in-registry `managed_by`
edge count, judged on the simulated effective tree in both editions.
Unmanaged, stale-token, and other-registry lanes hang under the designated
coordinator in `agentctl tree`, and watcher notices and `send --to-manager`
fall back to that coordinator, but the cap counts them for nobody. The
agent a start creates counts once for its own check and then, where it
records no edge, for nobody afterwards.

A live registry sampled read-only through `agentctl list` and
`agentctl tree --json` on 2026-12-16 shows the whole span on the wrong side
of that line: a designated coordinator with seven running lanes hanging
under it in the tree, `children_count` 0, and every lane
`manager-not-here`. Each lane names that registry and that coordinator by
name, with harness-ancestry proof, and all seven carry the same token,
which is not the coordinator's current token or one of its former tokens.
The coordinator record is newer than every lane. A revive keeps lineage
through `former_tokens`, but stopping a coordinator and starting its name
again, or handing over to a new one and stopping the old, mints a
generation no existing edge answers to. Nothing rewires the old
coordinator's direct reports, so replacing a coordinator zeroes its counted
span while every lane keeps reporting to it. `coordinator set` and
`handover` print no span warning either; only `--as-coordinator` refreshes
one, and it counts resolved edges only.

The other ways load passes the cap are the documented ones. A Python start
records no edge, so serial starts each count once at the root and leave an
unowned lane; Rust `--no-edges`, a profile with `record_edges: false`, and
an unproved caller do the same, and a `--no-edges` start from a full
sub-coordinator counts at the root instead. `manage --clear` un-owns a
lane. `adopt` warns only, while `restore`, `revive`, `promote`,
`attach-self`, and `rename` are exempt, so a stopped lane moved under a
full manager can be revived into load no cap-checked command saw. A
`manage` or `delegate` that adds nothing is allowed however far over the
destination already is. With no designated coordinator and no proved or
explicit manager there is nobody to cap, a corrupt record counts for
nobody and is named, a stopped parent keeps its live children, and a lane's
internal subagents are not registry records at all.

# Design

- One fitted guidance string, spelled the same in both editions, carried by
  every cap refusal and by the warning at 6. The first command creates the
  sub-coordinator in one start, with the registry, manager, and report
  names filled in and `--managed-by` explicit, so it works from any caller
  and past a profile that records no edges. The second delegates the same
  subset to an existing live sub-coordinator with room. `SUB`, `DIR`, an
  existing `PROFILE`, and a nonempty `BRIEF_FILE` stay placeholders,
  because agentctl invents no profile.
- The subset fits. Taking k of n counted reports leaves n - k + 1 and k,
  with k at least two, and the count named also leaves room for what was
  refused where one start can. Where no k fits, the text says no single
  sub-coordinator start can leave both managers inside the cap and names
  what an existing one could take first. A delegate into an empty
  destination takes its subset from the lanes it would have moved.
- The warning before the cap names counted reports only, because a lane
  that counted for its own check and left no recorded edge cannot be taken.
  That covers a start, a Rust `manage` or `delegate`, an over-cap `adopt`,
  and a root just designated with `--as-coordinator`.
- A refused `start --takes-reports` keeps the caller's own names and
  corrects them to the nearest count that fits, spelled as
  `--takes-reports …` on the same start command, so launch choices already
  made are not restated.
- Widening an existing lane rides beside the split, because related work
  whose context already matches a lane needs no new span. The text prints
  `set-effort LANE ultra` for a Muse or Codex lane, then one bundled brief
  telling it to use its own internal subagents or dynamic workflows and
  report one summary. Claude Code has no agentctl `ultra` level and no
  agentctl ultracode switch yet (#2924
  agentctl-live-effort-switch-verified, open), so the text says that instead
  of printing a command `set-effort` would refuse, and the guide and
  coordinator skill say a Claude lane already running ultracode takes the
  same brief.

# Acceptance Criteria

- [x] A plain start, `manage`, and `delegate` refusal each print the
  sub-coordinator start naming the full manager, the same subset delegated
  to an existing live sub-coordinator, the wide-lane commands, a `stop`
  command, and the setting. Neither edition claims a lane is finished or
  idle, and neither prints a Claude Code ultracode switch.
- [x] The subset fits both managers and leaves room for what was refused
  where one start can: twelve reports at a cap of 8 names six. Sixteen at a
  cap of 8, one at a cap of 1, and nine lanes delegated into an empty
  destination each say no single start can fit, with no start printed.
- [x] The warning at 6 carries the same fitted split and wide lane, named
  from counted reports only, in both editions. The differential pins the
  refusal core and a delegate warning across editions.
- [x] A refused `--takes-reports` subset is corrected in both directions,
  keeping the caller's names, and the impossible case names what an
  existing sub-coordinator could take first.
- [ ] A replaced coordinator's span counts again, or the replacement warns
  by name about the live lanes it left uncounted. This needs an owner
  decision, because counting every unowned lane reverses #3103. The narrow
  candidates are rewiring the old coordinator's counted direct reports
  during `handover`, warning on `coordinator set` and `handover` about
  same-registry lanes whose edge names the designated coordinator with a
  stale token, and a supported repair for those edges. Until one lands, a
  coordinator can record the manager for lanes it owns with `manage`.

# Notes

[galaxy_preview_int] Cap arithmetic, counted records, exemptions, lock
order, and exit codes do not change; this is the text a coordinator reads
and the guidance around it, in agentctl 0.28.1. No harness support changes,
so the matrix needs no cell. The live counts above came from the supported
read-only list and tree; no private configuration was read, so the
configured cap of that registry is not claimed here, only that its counted
span is zero at any enabled cap.
