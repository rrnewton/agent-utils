---
title: 'tick-hub-cli: the readers answer --json, and a tick keeps streaming its lines'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- tick-hub
- cli
created_at: 2026-12-23T11:11:42+00:00
updated_at: 2026-12-23T11:11:42+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next CLI slice after #3378
run-agent-prompt-cli, and the survey rather than the residue list picked it.
I measured the components against local branches with a commit since Dec 18
again: tick-hub still has no overlapping branch at all, while `agent-usage`
drags a version copy in a large in-flight tool's manifest and lock, the
planner and wrkviz now overlap the gh-identity work, and `herdr-run`'s
review is its allowlist and credential boundary, which shouldn't ride in a
conformance slice. farmd and agentctl aren't touched. The rest-of-the-suite
plan puts tick-hub beside agent-teams and asks only for conformance, plus an
honest line about what a tick costs.

Tick-hub makes the shared contract interesting in one place. Its report
isn't a report a program prints when it's done: a tick evaluates shell gates
that can take minutes, callers run it under a time bound that kills it, and
the code flushes each line as it's produced so what the tick already
determined survives. One JSON document at the end would throw that away, and
the line protocol is already the stable contract every caller parses. So the
readers get documents and the tick refuses the flag by name.

A probe at the pinned base found the familiar half-lines and one sharper
defect. `userguide` was only a flag, and that flag won over the tick behind
it; `--version tick` and `tick --help --bogus` succeeded in both editions,
the Rust parser because any help word in the tail printed help, argparse
because it prints help the moment it meets it. An empty path meant a
default: `--fired-state=` persisted to the default fired-state, `--state=`
read as no state at all, and `--run-log=` fell back to the environment. A
`--json` caller whose line was wrong got prose, and only `history` answered
the flag at all.

The number is surveyed. Across 2,097 refs, issue files that have ever
existed in reachable history run through 3384, with 3380 held by an
uncommitted worktree, and none of the 556 worktrees carries a 3385 file.
The survey is local, so a claim none of those sources holds means the lane
takes the next absent number instead.

# Design

- Readers answer one versioned document on standard output, and text
  doesn't move. `list --json` carries the config path as given beside the
  canonical config taken from the serializer the `json` command prints, so
  the document can't drift from the model. `state --json` carries the typed
  state, the running cadence the caller passed, and the protocol lines
  exactly as text prints them. Where they live, `plan --json` carries the
  clock it judged at and the due headers in config order, while
  `history --json` keeps every field it had and gains a schema beside them.
  A refused line that asked for the flag answers one `tick-hub-error/v1`
  document at 2 with the words still on standard error, whether the parser
  refused it or an input did. Only the exact `--json` after the command
  counts, and the value of a flag the named command itself takes is
  skipped, so `tick --config --json`, `--json=true` and anything behind
  `--` stay text. A value flag that belongs to another command isn't a
  value position for this one, and the bare top level and an unknown
  command take none at all, so the scan agrees with the parser about the
  word behind one instead of hiding a help or a JSON request the parser
  would have seen.
- `tick`, the conversion commands, the catalog and the guides refuse
  `--json` by name, before any gate runs or any state is read for a tick.
  Those refusals still answer the error document. Breaking, as a minor below
  1.0: `userguide` is the command and `--userguide` stays a hidden alias,
  help, `--version` and that alias stand alone, and an empty path refuses
  for every path flag. Nobody in this repository spells a refused form: the
  setup templates name a real config and state, and the skills now teach the
  command.
- There's no discovery and no `adv` tier in this slice, and each absence
  gets its reason in the help and the guide. Each manager owns its own
  config, and a tick runs the shell gates that file declares, so walking up
  from the current directory could let a checkout choose whose gates run.
  Tiering is the plan's second slice; this one changes no names, so it can
  land while the other CLI slices wait. The engine, the line protocol, the
  fired-state and run-log formats, cadence and the catalog checks don't move
  at all. The editions keep their known divergence: `plan`, `history`,
  drivers and the wider catalog live only in Rust, the Python edition keeps
  `--dry-run`, and the shared guide template already described the wider
  surface, which this slice doesn't pretend to close.

# Acceptance Criteria

Both editions' CLI tests drive the real entry point and parse standard
output once, whole. They pin the list document against the `json` command's
own config so neither can drift, the state lines against the text beside
them, and in Rust the plan clock and headers, the history schema over its
older fields, and a reader whose report won't write returning 1. The tick
refusal runs over a config whose gate touches a marker file, with the marker
and the fired-state both asserted absent, because a refusal that happened
after the gates would look identical in the document. Refusals cover an
unknown command, the flag before the command, a missing required flag,
missing config and state files, the guides and catalog, a bad history window
and empty paths, each with exact document keys and a needle only the real
refusal names, while `--json=true`, a path spelled `--json`, the flag behind
`--` and plain refusals leave standard output empty. Each edition also
puts a value flag from another command before `--help`, `--version` and
`--json`, at the bare top level and behind an unknown command beside the
real commands, because the two parsers disagree with a careless scan in
their own ways; a command's own value position keeps staying text, and a
repeated `--json` still earns the catalog's and the guides' named refusal.
Help, version and the alias refuse every half-line in both editions,
including `-hx` and `--help=tick`, and the help tests name `--json`
wherever a command takes or refuses it.

Locally the Python CLI tests pass and the Rust prescan compiles standalone,
since heavy builds don't run on this host. What that doesn't prove is the
Rust compile, clippy, packaging or the repository hygiene set. The farm's
selected validation is the real proof, a gate in position is owed after it,
and nothing outside tick-hub, its tests, its guides, its skill and the
changelogs is touched.
