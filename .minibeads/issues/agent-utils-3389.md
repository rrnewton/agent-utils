---
title: 'rebase-delta-guard-cli: --json is the whole of stdout when the guard refuses too'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T12:57:52+00:00
updated_at: 2026-12-23T13:26:12+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
puts `scripts/rebase-delta-guard` with setup and dispatch, among the
operator commands that ship nowhere, and the shared contract says `--json`
prints its record on stdout and nothing else, errors included. This guard
had no document at all. A lane that scripts a rebase could branch on the
exit code, and that part was already honest — 1 is a changed delta, 3 is
indeterminate and not a pass — but everything a caller needs beside it,
the four commits, the sizes, whether the record is still there, existed
only as prose.

Probing the parser turned up the sharper things, and they're all the same
shape: the line said something the tool didn't hear. `status` and `clear`
received no arguments at all, so `clear bogus` deleted a recording at exit
0 and a typo was indistinguishable from an instruction. `--repo` and
`--help` were pulled out of the whole line before any command saw it, so
`record --base --help` printed help and exited 0, discarding a line that
never recorded anything. An empty `--base` read as a missing one and fell
through to the upstream, which is exactly the guessed rebase identity this
tool was written to prevent. In `conflict-files`, a path containing a
newline refused only when the loop reached it, after the conflicts ahead
of it were already on stdout, so a caller that read the list before the
exit code acted on half of it.

The cold review pushed the same promise at its edges, and the sharpest
thing it found was a document that couldn't be written. Verify clears the
record before it prints, so stdout on a full disk destroyed the only copy
of the answer while the guard exited 0, and every other document, text
report and the help kept the code chosen before the write too. Without
`od` the encoder was worse in its own way, because it answered valid JSON
whose four commits were empty strings for a tool whose whole point is
identity. An empty first token made the scan invent a different command
line and eat the `--json` promised behind a bad word, a checkout whose name
ends in a newline quietly owned its sibling's record, and a signal during
the comparison left somebody's delta lying in `TMPDIR`, since a signal
isn't one of the returns that cleaned up.

A fresh survey picked this as the next slice rather than the residue list.
Across 620 local branches with a commit since Dec 18, the guard and its
tests have no overlapping branch at all, and no caller in the repository
spells its flags beyond the scripts README. Agent-usage still drags a
version copy into a busy manifest and lock, the planner and wrkviz overlap
the identity work, and gate and validate, local-ci-hub, wrkslots and
vibe-talk are all crowded. Farmd, identity and agentctl aren't touched.
Repository infrastructure as a component is busy, because it owns most of
`scripts/`, but this slice moves two files in it beside the shared root
changelog.

The number is surveyed rather than inherited. Across 2,108 refs, issue
files that have ever existed in reachable history run through 3388, no
commit message cites 3389, and none of the 563 worktrees carries a 3389
file. That survey is local, so publication wants the same recheck.

# Design

- Every command answers one document, and a refusal is
  `rebase-delta-guard-error/v1` carrying the command, the outcome, the
  exit code and the same words stderr got. Indeterminate keeps its own
  outcome and exit 3, because folding it into a plain error would lose the
  distinction the tool exists to make. No recording is `status`'s answer
  rather than a failure, so it gets the status document at exit 3, while a
  malformed record beside it is the error document.
- A comparison carries the four full commits, both sizes and file counts,
  and the differing-line counts. It doesn't carry the delta lines: they're
  unbounded, they can hold any bytes a repository can hold, and a caller
  that wants them can ask Git for the commits this document names. Text
  mode keeps its sample, counted from the files now rather than from a
  captured string, since command substitution strips trailing newlines and
  drops NUL bytes. `verify` clears the record before it prints, so the
  document can say whether the record is still there, and a clear that
  can't happen refuses instead of reporting a success it didn't finish.
- Output that can't be written to stdout exits 2 with the reason on
  stderr, whatever the verdict was. That covers every document, the text
  reports, both conflict lists and the help, and a broken pipe gets the
  same refusal as a full disk rather than killing the shell inside a
  builtin, because 1 and 3 would each claim a document the caller never
  received. An answer that prints nothing keeps its own exit, since
  there's no write to fail.
- The guard is bash with no JSON library, so the encoder judges bytes
  itself. Valid UTF-8 passes through with the usual escapes, the ranges
  covering overlong forms, surrogates and the end of the codespace, and a
  byte that isn't part of a valid sequence is shown byte-escaped the way
  the rest of the suite shows a name that isn't UTF-8. That spelling isn't
  a path a caller can open, and two paths can show the same spelling that
  way — a file named with the byte 0xFF beside one literally named with
  the escape — because a backslash is an ordinary path byte and the
  document makes no reversibility promise. The help says plainly that
  `conflict-files --null` stays the exact form, and the two flags refuse
  to combine. The encoder also dies when its byte source fails, whether
  `od` is absent, exits nonzero or returns malformed or short output, and
  it answers one plain error document that needs no encoding of its own.
  Record, verify and clear encode before they change anything, so a dead
  encoder doesn't leave a recording published or cleared behind its
  error.
- Only the exact `--json` before `--` earns a document, and a word is
  skipped only where the named command's parser would take it as a value.
  The flag behind a bad word still counts, `--base --json` stays a
  revision, `check --base --json ...` doesn't, and `--json=1` stays a
  usage error. Whether a command word has been seen is its own fact,
  apart from the word itself, because an empty first token is the command
  word and `'' record --base --json` hasn't named record at all. A known
  command the scan has already read is named in the error document too,
  even behind a bad global; null means the command was missing or unknown.
  Help stays text and now names both documents beside the exits, which it
  didn't state before.
- The state path comes from the absolute per-worktree git dir, with a
  sentinel against command substitution stripping trailing newlines, so a
  checkout whose name ends in a newline owns its own record at the root
  and from a subdirectory alike. Every temporary path the guard owns is
  removed by an EXIT trap whose source is one fixed word, which gives a
  signal the cleanup a return always had without turning a quote in
  `TMPDIR` into code, and clear judges a directory wearing either
  record name before it deletes the partner.
- A value somebody named must not be empty, in either spelling, and every
  command parses its own line: `--repo` and `--json` may stand before the
  command or with its options, `check -- ...` takes the rest as revisions,
  and `status` and `clear` refuse anything else. Repeated flags keep the
  last value, as they did before. The state format, the canonical diff,
  the linear-series rules and every exit code for a line that meant
  something don't move.

What's left stays left. The guard still has no `-C`, no discovery and no
`adv`, and it doesn't need them: Git already finds the worktree from where
you stand, `--repo` names another one, and six commands don't hide a daily
one. The record still isn't locked, so two guards racing one worktree can
interleave their recordings; that's a durability question about a
per-worktree file whose whole design assumes one rebase at a time, and it
belongs with whoever first needs concurrent rebases in one worktree
rather than with the command line.

# Acceptance Criteria

The tests drive the script as a subprocess, the way the existing file
does, and they read every document back as a strict caller would, since
Python's loader won't say no to a lone surrogate on its own. They pin the
exact keys of an unchanged and a changed comparison, a record, both
status answers, a verify that keeps and one that clears, an empty clear,
a missing recording, a bad commit, a malformed record, and a line naming
no command, with stderr and the exit asserted beside each. Hostile
conflict paths are planted in the index directly — a newline, a quote, a
backslash, a tab, valid astral text, a bad byte, an overlong form, an
encoded surrogate and controls — and the same fixture proves text mode
prints nothing, `--null` keeps the exact bytes, and the document shows
what a strict caller can read. The encoder also agreed with Python's own
surrogateescape spelling over 259 boundary and random byte strings in a
probe beside the tests. Ten new cases failed on the old code first.

The review round puts stdout on `/dev/full` for each document, verify
included, beside the text reports, both conflict lists and the help, with
the answers that print nothing kept at their own exits; a broken pipe gets
the same refusal. It fails the byte source every way available — absent,
nonzero, malformed and short — with the record asserted untouched, and
text mode still working without an encoder. The empty token sits beside a
bad word, a known command behind a bad global and a command in a value's
place, a newline checkout stands next to its sibling, and the signal case
waits on the shim's own ready file rather than a clock before it sends
SIGINT and SIGTERM to the whole process group. A directory wearing either
record name and the two paths that show one spelling close it out. Eight
of the nine cases written first failed on the reviewed code, the collision
being the designed stop, and the file passes 49 cases with the broken-pipe
case beside them.

No tool version moves, because repository infrastructure doesn't carry
one. A delta review of the successor comes before any farm run, and the
farm owes the selected validation, which is where the neighbouring
infrastructure tests and the whole-tree types step run. A gate in
landing position comes after that,
and this slice doesn't claim it.
