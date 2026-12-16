---
title: 'direct-report-cap-guidance: cap warnings and refusals name the sub-coordinator split and the wide lane that fit'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-16T18:53:58Z
updated_at: 2026-12-16T21:00:44Z
closed_at: 2026-12-16T19:35:06Z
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
span. The counting rule stays the deliberate decision in #3103, because
reversing it would charge one team for another team's lanes in a shared
registry; the fix instead keeps the recorded edges attached to the
coordinator who holds the designation, repairs the ones an earlier
replacement stranded, and warns where the tree still shows materially more
than the cap counts.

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

- A coordinator replacement rewires the old generation's reports at the
  one seam every path reaches, `coordinator_set`: a plain set, `handover`,
  `stop --handover-to`, health turnover's same-name replacement, and
  `--as-coordinator`. A report names this registry and a token the old
  generation answers to, from its readable record or from the archive a
  turnover left, so a lane from before a revive or a rename moves with the
  rest. Every readable lifecycle moves before the designation does, under
  chat-binding, designation, sorted lane lifecycle, and cap locks, and the
  cap refuses nothing. Unowned lanes, other-registry lanes, a
  sub-coordinator's reports, the new root, and the old coordinator itself
  are never claimed. Where the rewired edges would leave the new root in
  a raw cycle, its own manager edge clears first under the same locks:
  the cold review found that promoting a nested lane otherwise hid a
  cycle in the effective tree while the strict checks refused the very
  split the warnings print. Refusing the replacement is not the remedy,
  because it strands a team on a coordinator it cannot replace.
- `agentctl coordinator repair-reports [--from OLD] [--apply]` covers what
  an earlier replacement already stranded. The default is a dry-run audit
  that takes no lock and writes nothing. A stranded report names that
  coordinator and this registry with a token no readable record here
  answers to, so the same name and registry are the whole proof where the
  token no longer is — a name, not a designation history, so an earlier
  ordinary agent of that name leaves its lanes in the audit for the
  operator to judge. `--apply` refuses while any record is unreadable,
  because that record might answer to a token the audit calls stranded,
  and it clears the coordinator's own edge where the repair would close a
  cycle. `--from OLD` names the coordinator a different-name handover
  left behind, and the warning describes that name's set. The report
  carries the exact `--apply` command for its registry, with no free text
  out of a record.
- A success warns in both editions when at least three live tree children
  hang under a manager without counting, judged on the tree the change
  leaves and naming those lanes whole. The warning never refuses and never
  counts them, and a stranded subset carries its audit and repair commands.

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
- [x] A replaced coordinator's span counts again. A different-name set
  and `handover` rewire the old token's reports, a former-token lane from
  before a revive and rename and a stopped lane included, and health
  turnover's same-name replacement rewires lanes carrying either archived
  token. Unowned, other-registry, other-name, and sub-coordinator lanes
  keep their edges, `created_by` does not change, and a replacement over
  the cap warns rather than refusing. `coordinator set` and `handover`
  print the new root's span warnings. The cold review's shapes are pinned
  directly: a nested promotion clears the cycle and then runs the printed
  split, `stop --handover-to` and an adopt's `--as-coordinator` rewire
  through their own paths, and `turnover_coordinator` itself rewires what
  its stop archived.
- [x] `coordinator repair-reports` audits stranded same-name,
  same-registry edges without writing a file or a lock, and `--apply`
  rewires that set, over the cap included and safe to repeat, clearing
  only the coordinator's own edge besides it where the repair would close
  a raw cycle. `--from OLD` repairs a different-name handover and warns
  about OLD's set, a self-token edge is not stranded, a record that cannot
  be written is named in `failed` with exit 1 through the real CLI, and
  nobody designated, an invalid `--from`, or an unreadable record under
  `--apply` refuses with exit 1.
- [x] Both editions warn when live tree children materially exceed the
  counted span, at three uncounted lanes and not at two, with the stranded
  audit and repair commands where some are stranded. The start still
  succeeds, a cap turned off says nothing, a delegate is judged on the
  tree it leaves, adopt warns in both editions and a real delegate carries
  its warning, and the differential pins the warning and the Rust audit
  across editions.

# Notes

[galaxy_preview_int] Cap arithmetic and counted records do not change. The
guidance half is agentctl 0.28.1; the repair commit carries its own bump,
agentctl 0.31.0, because a new subcommand beside automatic rewiring is a
feature rather than a patch, and 0.28.2, 0.29.0, and 0.30.0 (#3135
org-move-team-speaker) were already claimed by in-flight work when the cold
review was folded. The assembly owns the final
order if it lands these differently, but the bump and its heading ride in
the commit that earns them, with every copy. The lock order is the one the
#3135 org-move-team-speaker review settled — binding, designation, sorted
lifecycle, identity where a path takes it, then the cap leaf — and the queue
crate, the chat-binding lock, and the guide all carry the proof. The rewire
stays in `coordinator_set_in`: a shared designation half that a tree move
calls directly must not inherit it, because rewiring the old coordinator's
reports there would defeat that command. The assembled tree proves both
halves: the live-shape org test leaves those reports where its plan put
them, a live alias beside its target no longer hangs the exact-name
rewire locks, and a real set and root move take turns in both orders
inside a 30-second bound. No harness support changes, so the
matrix needs no cell. The live counts above came from the supported
read-only list and tree; no private configuration was read, so the
configured cap of that registry is not claimed here, only that its counted
span is zero at any enabled cap. No live registry was mutated for this fix:
for a registry in that state, audit with `agentctl --registry REGISTRY
coordinator repair-reports`, then repair with `agentctl --registry REGISTRY
coordinator repair-reports --apply`, using the exact command the audit prints
in `repair_command`.

The issue was renumbered from 3128 to 3129 before landing, because an
in-flight branch already files #3128 agentctl-pi-headless. The new number
was verified free below 3200 across every local and remote ref and every
worktree's issue files, and every reference moved with it.
