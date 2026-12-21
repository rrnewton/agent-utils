---
title: 'farmd-cli-slice1: one command table, grouped help, and a JSON form for errors, with no renames'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- farmd
- cli
created_at: 2026-12-21T17:14:01+00:00
updated_at: 2026-12-21T17:14:01+00:00
---

# Description

[galaxy-preview mu-shadow] Farmd's help was hand-written beside its parser,
and it had already drifted from it in the small ways that come first. The
Linux usage listed four `htcondor` subcommands where seven exist and a
`token` usage error named three verbs where five do, while the Windows
client kept a second usage string and a separate list of the commands it
refuses, so a command could read as available in one place and refuse in
another. None of that is damning for a prototype, but strangers run this
binary and its portal, and names that haven't hardened yet are exactly the
ones worth getting honest early.

Two parser behaviours mattered more than the drift. `--help` anywhere in
the arguments printed help, whatever option it was meant to be the value
of, so a label of `--help` couldn't be typed at all and a misplaced flag
read as a request for documentation. And a script had no JSON form for
failure: `health` answers JSON at every exit code, the job verbs mostly
answer JSON already, and then a usage error made the caller parse prose on
stderr. The maturity claim had drifted too, in the other direction. The
quickstart and the user guide say plainly that farmd is an experimental
trusted-machine prototype, while neither platform's usage said so and the
registration portal said nothing either, which lets the two surfaces a new
user meets first imply more than the guides deliver.

This is slice 1 of the CLI cleanup, and it changes no names. There's no
`adv`, no prefix matching, no alias, and nothing about credentials,
classification, profiles, or the wire moves, because the slice that groups
help shouldn't also be the slice that breaks the portal, the installers,
or a deployed worker unit.

# Design

- One command table in the CLI drives everything a reader can see about the
  surface. A row carries the name, which audience the command belongs to, a
  Linux summary and a Windows summary where the client carries the command
  at all, its subcommands, whether it's hidden, and how it answers
  `--json`. Both platforms' usage rows render from it, grouped by audience
  — submitting work, running a machine, operating a farm, learning more —
  with the group headings standing apart from the two-space rows a script
  may already be reading. The Windows client-only refusals, the subcommand
  lists in usage errors, the unknown-command answer, and which commands
  have help all read the same table, since a second list is how the drift
  started. Both usages render and test on Linux, because a Windows row
  nobody can test is a row that drifts again. The preamble and footer prose
  stays per platform, with the stale counts fixed, and every visible
  command keeps its name and its place; grouping says which commands are
  yours without moving any of them. The hidden helpers stay hidden and
  their arguments don't change at all, since argv there is a wire format
  between farmd and whatever spawned it.
- `--help` and `-h` work in command position only, and this is the one
  breaking change in the slice. `farmd --help`, `farmd <command> --help`
  immediately after the command or a known subcommand, and
  `farmd help <command>` print
  documentation. Anywhere else the flag belongs to the parser that's
  already running: `--label --help` is a job labelled `--help`, and a
  `--help` sitting in option position later in the line is an unknown
  option rather than a help request that swallows the rest of the command.
  The callers that exist — the installer's probe, the tests that ask
  `submit` for help — already use the command position, so they don't
  change, but a person who learned to append `--help` to a long line will
  now get an error naming the option, and that's said plainly in the
  changelog rather than dressed up as a fix with no cost.
- `--json` is global, and it stands only before the command:
  `farmd --json <command> ...`. Under it, a failure — a usage error or a
  runtime one — prints one JSON document on stdout,
  `{"schema":"farmd/error/v1","command":<name or null>,"error":<message>}`,
  with the same message still on stderr for the person watching. A bare
  `farmd --json` is that document with no command named, rather than a
  usage page a parser can't use. Exit codes don't move anywhere: errors
  are 1, `health` keeps 0, 2 and 3 for its verdicts with a usage error
  still 1, and the HTCondor wrapper's retry bit stays outside this
  entirely. Commands that already printed JSON keep their documents byte
  for byte, because something is parsing those today and a cleanup isn't a
  licence to reshape them. The text readers gain versioned documents
  instead: `--version` answers `farmd/version/v1`, and `identity`,
  `token list`, `token revoke`, `token bind-worker-view`, `doctor` and
  `storage audit` each answer one document
  carrying what their text carried.
- One document means one, including where farmd prints and then fails.
  `wait` prints the finished job and then errors when the job didn't
  succeed, and `doctor` exits 1 over a report that can't run jobs; under
  `--json` each prints its document and nothing after it, since a second
  error document would make stdout unparseable exactly when a caller most
  needs it. The exit code still carries the verdict, which is what `wait`
  and `doctor` callers already read.
- Some commands have no JSON form, and they say so before doing anything.
  Documents (`quickstart`, `userguide`, `help`, and `--json --help` with
  them), the daemons and long-running surfaces (`serve`, `worker`,
  `dashboard`, `tray`, `machine-service`), `unit-templates`, `install gui`, `token mint`,
  and `htcondor` refuse `--json` upfront, and the refusal itself is the
  `farmd/error/v1` document. The reasons differ and they're worth keeping
  apart. A minted token is a secret shown once in plain form, and it isn't
  going to acquire a second machine-readable copy of itself; the refusal
  happens before the mint, so a refused call mints nothing.
  `mint-pairing` already answered JSON and keeps doing so, since a pairing
  code is what a caller asked a program for. HTCondor's surface is mostly
  protocol — class advertisements, pool templates, a wrapper and launcher
  that other programs start — and wrapping another system's documents in
  ours would help nobody. A daemon that runs until it's stopped hasn't got
  one answer to print.
- Maturity reads the same everywhere a new user meets it. Both platforms'
  usage gains one honest line beside the guides' existing claim, and the
  portal, which claimed nothing at all while walking a stranger through
  downloading a binary and enrolling a machine, now says the same thing in
  the same words. Nothing is walked back, because the guides weren't wrong;
  the surfaces around them were silent.

# Acceptance Criteria

- A table test holds the surface against itself on both platforms, from
  Linux. Every command in the table has help or is a guide, the version, or
  hidden by a stated rule; every help text belongs to a command in the
  table; the usage rows are exactly the visible commands for that platform,
  under their group headings; the subcommands a command declares all appear
  in its help, so `htcondor`'s seven and `token`'s five can't shrink again
  without a red test; and the Windows client-only list comes from the table
  rather than standing beside it. Where the test can't reach — a dispatch
  arm nobody added a row for isn't reachable at all, since the dispatch
  refuses names the table hasn't got — a comment says so instead of
  letting the test imply a proof it hasn't got.
- `--help` has cases for each position it can land in: alone, immediately
  after a command, through `help`, as an option's value reaching the
  command's own refusal rather than printing documentation, and late in the
  line as an unknown option. The installer's probe and the existing
  `submit --help` tests still work unchanged.
- `--json` purity is asserted by parsing stdout, not by reading it. An
  unknown command, a missing command, a usage error and a runtime failure
  each produce one `farmd/error/v1` document and nothing else on stdout,
  with the message still on stderr and the exit code unchanged. `doctor`
  over an unhealthy report and `wait` over a job that ended badly each
  print one document and exit 1, `health`'s usage error is JSON at exit 1
  while its verdicts keep their codes, and `--version`, `identity` and
  `token list` answer their documents. A refused `token mint` mints
  nothing, which the test proves from the state directory rather than from
  the message, and the document, daemon and HTCondor refusals each arrive
  before any effect.
- Farmd moves to 0.61.0 in every copy — the crate manifest and the lockfile,
  with the runtime reading the manifest as it already did — because a global
  flag and a breaking help rule are a minor below 1.0, not a patch. The
  farmd changelog names the `--help` change as breaking, the weekly index
  gains its line, and the quickstart and user guide teach the grouped help,
  the help positions, `--json` and its refusals in the same commit. The
  embedded guides are links to those files, so there's no second copy to
  drift.
- The path-selected contract gates the exact final tree. A red that also
  reproduces at the untouched base isn't this change's to waive silently,
  and a run over a predecessor tree classifies reds without standing in for
  that gate.

# Notes

[galaxy-preview mu-shadow] What this doesn't do is most of the plan, on
purpose. Tiering by audience under `adv`, prefix matching, the paved
`submit --wait --collect` path, an `install` that plans and asks, and the
guard audit over `token revoke`, `cancel` and `install apply` all stay
later slices, and this one groups the help so that tiering has something
honest to tier. Project discovery isn't here either; a project file may one
day supply a profile name, but it may never supply credentials, a server
key, or a classification lower than the one a person typed, and that
decision deserves its own slice rather than riding along with a help
renderer. The `FARMD_*` environment variables keep their names and their
silence for now, since naming the ones a user may touch belongs with the
tiering that decides whose help they appear in. Nothing about state, the
wire, token files, pinned keys, the dashboard credential, or classification
semantics changes anywhere: a CLI cleanup that moves state isn't one.
