---
title: 'farmd-cli-slice2: adv tiering with hidden aliases, so the top level stays the two first days'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- farmd
- cli
created_at: 2026-12-21T18:06:35+00:00
updated_at: 2026-12-21T18:06:35+00:00
---

# Description

[galaxy-preview mu-shadow] Slice 1 (#3352 farmd-cli-slice1) grouped the
help and moved nothing, which left farmd's top level listing the queue
server, the token verbs and a cache-custody proof beside the commands
somebody types on their first day. There are really two first days
here, and the help shouldn't pretend otherwise. A person who submits
work lives in `submit`, `wait` and `collect`, while a person who owns
a machine starts at the portal and ends with `health`. This slice
tiers the surface along that line: both days keep the top level, and
the operator commands move flat under `farmd adv`, with every old
spelling kept as a hidden alias, because rendered units, the portal,
installers and other programs in the suite all name binaries they
didn't upgrade.

A caller grep corrected the plan before code did, in the places where
the plan had aged. `hold`, `release`, `reorder`, `mode`, `config` and
`uninstall` all postdate the inventory and they're daily verbs, so
they stay at the top rather than being tiered by someone's taste in a
sketch. `machine-service` is a daemon, but the plan's paragraph doesn't
name it and its service registration spells it, so it stays too, and
`doctor` stays where the suggested help put it. That leaves the top
level honest without pretending it's the plan's sketched dozen. Tray
was the arguable one, and the journey settles it: the installer and
the launcher start the tray, while the machine's owner uses the icon,
the dashboard and `mode`, so what's left on the command line is
inspection and debugging and it belongs under `adv`.

The grep is also why no programmatic caller flips in this commit. The
portal takes the farmd binary as an argument and upgrades separately
from it, the cache-custody proof runs an operator-named binary,
print-only templates name whatever binary the operator gave them, and
an installer-written unit outlives a downgrade. Aliases carry all of
them for a cycle, and nothing reads another process's farmd argv,
which the lane checked, so the only readers learning `adv` are the
dispatch and the usage-row tests.

The number is surveyed rather than assumed, and the survey ran fresh
above 3349 instead of inheriting slice 1's. After a fetch, 1,736 refs
hold only 3350, 3351 and 3352 as issue files, 16,224 commit bodies
cite nothing in 3353-3450, 6,248 unique issue blobs don't mention the
range, and all 379 worktrees hold nothing past 3352, with top-level
scratch holding no claim either. The one refname hit in range pins a
commit rather than naming an issue, read rather than counted. If an
in-flight claim exists that none of those sources holds, the lane takes
the next absent number instead, and nothing else here moves.

# Design

- Slice 1's one command table gains a tier, and a prescan
  canonicalises `adv <command>` to the command the existing parser
  already owns. The same rows drive both platforms' top-level usage
  and `adv` listing, prefix matching, the alias notes and the Windows
  refusals, since a second list is how the drift started the first
  time. `serve`, `worker`, `token`, `unit-templates`, `storage`,
  `governor`, `tray`, `ping`, `identity`, `accept-cache` and
  `htcondor` move, flat, with no groups for a reader to guess at; a
  family moves with its verbs intact, because tiering a parent while
  scattering its children would be worse than either extreme. One
  parser per command is also what makes the alias guarantee trivially
  true, and its cost is accepted for one cycle: a command's own help
  may still show the old spelling in its usage line, which names a
  working alias rather than a command that doesn't exist.
- HTCondor splits the way its audience does. `farmd adv htcondor`
  teaches `attrs`, `pool-templates` and `pool-check`, the three an
  operator runs. `wrapper`, `launcher`, `launch` and `capacity-ad` are
  protocol that other programs start, so they stay off that listing,
  running one under `adv` refuses it by name, and their old argv is
  untouched, the wrapper's retry bit included. The command's help
  still documents the whole surface, because an operator is who
  installs the protocol. Hidden helpers don't move either, and the
  prescan never looks inside their arguments, since argv there is a
  wire format between farmd and whatever spawned it. A value that
  happens to be the word `adv` isn't looked at for the same reason.
- Prefixes work inside `adv` and nowhere else, at the command word
  alone, with an exact name always winning. An ambiguous prefix lists
  its candidates in listing order and exits 1 rather than guessing, an
  unknown one points at the listing, and neither a top-level command
  nor any subcommand prefixes, so `adv token mi` runs nothing. Bare
  `farmd adv`, `farmd adv --help` and `farmd help adv` print the same
  listing, `farmd help adv <command>` prefixes the way the command
  does, and help still stands in command position only. Scripts and
  skills always spell commands in full, and the guides never show a
  prefix as if it were a name.
- Aliases are invisible and byte-quiet. An old spelling prints nothing
  extra on stdout, ever; the note goes to stderr and only when stderr
  is a terminal, because callers that capture both streams would break
  on a note they never asked for, and a pipe sees exactly what it saw
  before. Protocol subcommands earn no note, since their spelling
  hasn't moved, and neither does a command a build hasn't got.
  `--json` still stands only before the command, which now means
  before `adv`, and an option in the middle is a usage error rather
  than something the scan places by guessing. Nothing about output
  changes: defaults stay byte-identical, `--json` documents keep their
  schemas, a `farmd/error/v1` document keeps naming the canonical bare
  command however the caller spelled it, and exit codes keep their
  meanings throughout. A bare `farmd --json adv` refuses as a document,
  since a listing is prose, while the commands under it answer the
  flag exactly as they did at the top level.
- Rendered units, the portal, installer-written launchers and
  templates keep the old spelling for this cycle. A unit outlives a
  binary upgrade and a downgrade alike, a template names a binary the
  operator chose, and the portal upgrades on its own schedule, so
  flipping any of them now would buy tidiness at the price of a farm
  that stops starting. No agentctl, gate or wrkslots code changes at
  all, since the aliases carry those callers and touching them would
  only grow the gate. The guides follow the same rule and say so where
  a reader meets it: machine argv — the HTCondor wrapper's `exec`
  line, unit examples, a cron line — stays old deliberately, while a
  command a person types moves to `adv`, so seeing both doesn't read
  as drift.
- Windows isn't a mirror, so its listing is shorter and nobody should
  pretend otherwise. `adv` there runs `ping` and `tray`, the farm's own
  operator commands are named as absent beneath them rather than
  listed as rows that refuse, and calling one refuses as
  `windows-client-only:` under either spelling. Their help stays
  reachable behind that refusal, which prints first, because the
  machine that watches a farm still needs to read about it. Both
  platforms' listings render and test on Linux, since a Windows row
  nobody can test is a row that drifts again.
- Two slice 1 residues fit here and they're folded in rather than left
  for a third slice to remember. `mode`'s `paused`, `pause-1h` and
  `pause-4h` become aliases in the table, so help works after them and
  the guide documents them beside the durations `pause` already read
  — `indefinite`, `60m` or `60`, and `240m` or `240`. An unknown
  command answers in one line instead of carrying the whole usage
  inside its error, which mattered most under `--json`, where a caller
  wanted a name and a pointer and got a document the size of the help.
- Environment variables get the plan's treatment, because tiering is
  what decides whose help they appear in. `FARMD_UPDATE_CHECK_SECS`
  (the self-update interval, 10800 seconds by default) and
  `FARMD_WSLCONFIG` are named in the help of the commands that read
  them and in the guide. `FARMD_SCOPED_GPU_DUTY=1` and
  `FARMD_GOVERNED_CONDOR_PROOF=disposable` keep the operator
  documentation they already had, and every other `FARMD_*` name gets a
  comment saying it's an internal seam and unsupported, so the silence
  in help reads as a decision rather than an oversight.

# Acceptance Criteria

- A table test holds the surface against itself on both platforms,
  from Linux: the top level, the `adv` listing, the hidden helpers and
  the Windows split. A new command fails it until somebody decides
  which tier it belongs to, a command listed in two places fails it
  too, and the subcommands a command declares still all appear in its
  help, HTCondor's seven included, even though only three of them are
  taught under `adv`. Where the test can't reach — a dispatch arm
  nobody added a row for isn't reachable at all, since the dispatch
  refuses names the table hasn't got — a comment says so.
- Prefix and alias behaviour has its own cases: exact-wins, an
  ambiguous prefix asserting its candidate list and exit 1, an unknown
  `adv` command, a top-level prefix and a subcommand prefix still
  refusing, and alias tests on both a terminal and a pipe, since the
  whole promise is that one notes the new spelling on stderr and the
  other says nothing anywhere. Reached both ways, a moved command
  prints identical stdout and keeps its exit code, and a `--json` alias
  invocation still parses as one document naming the bare command.
- Help forms are covered where a person might actually type them — the
  top level, bare `adv`, `adv --help`, `help adv`, `help adv <command>`
  by full name and by prefix, a moved command's help by either
  spelling, and `mode`'s aliases in command position. On Windows the
  listing names what's absent and an absent command's help still
  prints behind its refusal, judged from the same rows that refuse.
- The edges that already bite keep working. Protocol refuses the `adv`
  spelling by name while its old argv and its help stay whole, the
  hidden helpers aren't scanned, `--json` inside `adv` is a usage error
  and a bare `farmd --json adv` refuses as a document, a refused
  `token mint` still mints nothing under either spelling, `--help` as
  an option's value is still a value, and an unknown command's error is
  one line under `--json` as well as without it. Nothing rendered or
  printed changed spelling, which the unit and template tests pin
  rather than the commit message claiming.
- Farmd moves to 0.62.0 in every copy — the crate manifest and the
  lockfile, with the runtime reading the manifest as it already did —
  because a tiered surface is a minor below 1.0, not a patch. The farmd
  changelog and the weekly index gain their entries, and the
  quickstart, user guide, operations runbook, HTCondor page and README
  teach the `adv` form in the same commit, the alias and the deliberate
  machine spelling noted where a reader meets them and historical
  changelog entries left alone. The embedded guides are links to those
  files, so there's no second copy to drift.
- The path-selected contract gates the exact final tree. A red that also
  reproduces at the untouched base isn't this change's to waive silently,
  and a run over a predecessor tree classifies reds without standing in
  for that gate.

# Notes

[galaxy-preview mu-shadow] What this deliberately doesn't do matters as
much as what it does. No alias is removed and no rendered or printed
command changes spelling, for at least one release cycle past a clean
caller grep that includes units, installers and the portal on other
machines, not just this checkout, and farmd being young enough to retire
aliases faster than agentctl isn't a reason to retire them before that
grep exists. The paved `submit --wait --collect` path, an `install`
that plans and asks, and the guard audit over `token revoke`, `cancel`
and `install apply` stay in slice 3, where the plan put them. Project
discovery isn't here either; a project file may one day supply a profile
name, but it may never supply credentials, a server key, or a
classification lower than the one a person typed, and that decision
deserves its own slice rather than riding along with a listing. Nothing
about state, the wire, token files, pinned keys, the dashboard
credential, classification semantics, schemas or exit codes changes
anywhere, and the wire verbs keep their bare names, since a spelling a
person types isn't a protocol. A CLI cleanup that moves state isn't one.
