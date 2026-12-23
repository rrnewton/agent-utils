---
title: 'agent-scratch-cli: --json on every report, refusals included, and no discovery on purpose'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- agent-scratch
- cli
created_at: 2026-12-23T00:46:14+00:00
updated_at: 2026-12-23T00:46:14+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
calls agent-scratch close to done, because it's already dry by default and
it just needs `--json` and discovery. Half of that survives a recount.
`--format json` existed, but `init` accepted it and printed the
human install plan anyway, and a refusal printed only prose on stderr, so
a script had nothing to parse exactly when it needed an answer most.
Discovery doesn't survive at all. The configuration is the root-owned
`/etc/agent-scratch/config.json`, and the helper requires a root-owned
chain to it. Letting the current directory pick a configuration would let
whoever wrote a directory point the client at another image, so this slice
says that in the help and the guide rather than adding a walk.

The number is surveyed rather than inherited. Issue files that have ever
existed in reachable history run through 3365, with 3350-3354 the agentctl
and farmd CLI slices, 3356-3357 dagrun, 3358 agent-teams, and 3355 plus
3359-3365 work in other lanes, which is easy to miss if you read only main.
Commit messages across every ref don't cite 3366, and no worktree carries
an uncommitted issue file for it. If an in-flight claim exists that none of
those sources holds, the lane takes the next absent number instead.

# Design

- `--json` stands before or after the command, on all six commands that
  answer a report. The rows don't gain a wrapper or a schema field, because
  installed reaper units spell `--format json`, the JSON is the stable
  surface, and a cleanup shouldn't move it to look tidy. The unit itself
  parses nothing; it's a oneshot whose stdout goes to the journal.
- A refusal prints one `agent-scratch-error/v1` document on stdout, with
  the command, the message and the exit code, while the words still go to
  stderr for whoever is watching. Argparse raises some usage errors itself,
  subparsers included, so the parser class answers the same document at
  exit 2 and then lets argparse print its usage. Only the spellings a
  caller writes earn that document; an abbreviation still parses, it just
  doesn't turn a broken line into JSON. Refusal is the honest word here,
  because only `ScratchError` gets a document and an unexpected failure
  such as a helper timeout doesn't. End of input at the human gate does
  become a refusal, though. Stdout carries the document alone, which
  means the gate's prompt belongs on stderr rather than in
  `input(prompt)`, and only stdin and stderr need a terminal, so a gated
  report may redirect its JSON.
- An unclean reap keeps its rows at exit 1. The rows are the report, and
  replacing them with an error document would throw away the findings the
  caller ran it for. `init --print-install --json` wraps the plan whole in
  `agent-scratch-install-plan/v1`, because sudoers lines don't want
  invented fields, and the guides refuse `--json` outright. `--help` and
  `--version` aren't reports and stay text on purpose.
- `--format` and `--userguide` become hidden aliases rather than
  disappearing, `release` and `reap` gain `--dry-run` for the default they
  already had, and a line that contradicts itself refuses at exit 2 before
  touching anything. That includes `--userguide` beside any command,
  since the alias used to win over the command after it, and
  `--print-install` beside `--apply`, which silently applied. No `adv`
  tier: eight commands don't hide the daily ones, and the lifecycle now
  reads before the guides. State formats, the helper's argv and the root
  proof don't change, and neither do the exit codes of lines that meant
  something; the contradictions above are the exception, because they move
  to 2.

# Acceptance Criteria

A hermetic test drives the real CLI over the directory backend and parses
every report's JSON once, the gated `init --apply` and force-release
included, with the real `input()` reading a terminal stdin while stdout
isn't one. It also covers the plan in both forms, every JSON spelling over
`list`, exact key sets for list and reap rows, a refusal as a document
beside its stderr words, unclean rows that stay rows, dry runs that delete
nothing, each contradiction at exit 2 with its command named, argparse's
own errors in a subparser and at the top level, plain errors that leave
stdout empty, and the hidden aliases still answering without appearing in
any help screen. The full
`py/tests/test_agent_scratch.py` passes locally. The farm still owes the
selected gate, and nothing here touches btrfs, sudo or a real image, so the
root proof isn't claimed again.
