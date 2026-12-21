---
title: 'agentctl-cli-slice1: -C first, grouped help, and versioned JSON reads, with no renames and no default change'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- agentctl
- cli
created_at: 2026-12-21T06:49:24+00:00
updated_at: 2026-12-21T06:49:24+00:00
---

# Description

[galaxy-preview mu-shadow] Agentctl has the largest command surface in the
suite, and its top level didn't help anyone find a verb in it. There was no
way to point a command at another project without changing directory in the
shell first, the help listed every command flat, and the core reads carried
no versioned contract a script could rely on.

A recount and a caller grep corrected the plan before code did. Upward
registry discovery and token redaction already shipped, nothing is
Python-only any more, and live scripts parse the default JSON of `list` and
`status` without a flag. So this first slice renames nothing and changes no
default output, because a cleanup that breaks its callers on day one isn't
one.

The number is surveyed rather than guessed. The survey covered every local
and freshly fetched remote ref, commit-message citations, the contents of
every unique issue blob, uncommitted issue files in every registered
worktree, and the in-flight claims on disk. #3350 appeared in none of them,
and the block below it is reserved for other work, which is why this sits
above that block rather than in a nearer gap. This file rides with the
landing replay rather than the first farm tip, since adding it earlier
would have moved the exact tree under test for no gain.

# Design

- `-C DIR` (also `--chdir`) changes directory for real before the parser
  runs, repeatable and cumulative as `git -C` works, so upward `.agentctl`
  discovery and every relative path start there. It stands only before the
  command, which keeps the lean hook refusing it, and a directory that
  can't be entered is named with exit 2 before `--help`, `--version` or a
  parse error about some later word. A word the prefix scan can't place
  ahead of it leaves the line to the parser, in both editions.
- Service discovery folds a unit's own `-C` chain in the same way, makes the
  unit's directory physical where it stands, and then resolves its registry
  as the command does: from that directory, the unit's own environment and
  script assignments, and its home. `restore-teams` keeps no discovery, so
  a hand-written nested unit isn't attributed to a `.agentctl` that doesn't
  exist. Printed exact commands pin the discovered registry and the Herdr
  absolute where the command ran.
- The top-level help groups the commands by job, with one-sentence summaries
  read from the parser rather than kept by hand. It lists only `-C`,
  `--help` and `--version`, and it leaves every command's own help whole. A
  test holds the group table against the parser exactly, so the next command
  can't land in no group.
- The core reads answer `--json` with a schema. `agentctl-list/v1` also
  names the registry that answered, and status's schema replaces the
  record's storage schema in that document only. `receipt`, `tree`,
  `history` and `requests` carry theirs the same way, and a runtime failure
  under `--json` prints one `agentctl-error/v1` document beside the same
  stderr and exit. Documents that exit nonzero print themselves, never an
  error envelope, and parse errors stay prose.
- The edges keep their promises too. A `..` through a link stays in the
  registry a listing names, `read --json` masks token-shaped strings in
  plain terminal text unless `--show-tokens` is given (a message id in pane
  text masks too, and the help says so), and a broken pipe under `--json`
  isn't answered with a second document. The cross guard folds the whole
  `-C` chain in before judging a relative fixture, registry or default,
  terminal flags included, and it refuses a chain that leaves the case.

# Acceptance Criteria

- Both editions agree on the `-C` spellings, accumulation, bad-directory
  errors and prefix-scan boundaries, and the differentials carry those
  cases rather than each edition asserting its own reading.
- The help test proves the group table against the parser: every visible
  command once, nothing hidden, nothing missing.
- Defaults without `--json` stay byte-identical for `list`, `status`,
  `doctor`, `profiles`, `capabilities` and `read`, and the versioned
  documents keep their exit codes, including an incomplete listing.
- Agentctl moves to 0.44.0 in every copy — manifests, runtime constant and
  lockfile — with the changelog entry and the guide, quickstart and skill
  updates in the same commit.
- The landing replay gates as the path-selected contract on its exact tree.
  Farm tests on a predecessor tree classify reds; they don't stand in for
  that gate, and a red that also reproduces at the untouched base isn't this
  change's to waive silently.

# Notes

[galaxy-preview mu-shadow] Later decisions stay later. `adv` tiering, a
human-readable default, the no-project error and Python stubs for the
commands it doesn't list each want their own issue, because each one can
break a caller in a way this slice deliberately can't. The recount at the
base was Rust 91 top-level commands (87 visible) with 15 families holding
98 verbs, and Python 57 registered of which 38 work.
