---
title: 'herdr-run-cli: --json is the whole of stdout when the wrapper fails too'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- herdr-run
- cli
created_at: 2026-12-23T11:54:11+00:00
updated_at: 2026-12-23T11:54:11+00:00
---

# Description

[galaxy-preview mu-shadow] The rest-of-the-suite CLI plan pairs herdr-run
with gh-paced and asks for help that states the boundary, and the shared
contract says `--json` prints its record on stdout and nothing else,
errors included. Herdr-run's surface was already the conformant half of
that pair — two levels that don't document each other, blind globals
refused by name, documents for the readers — so a fresh survey looked
for what a script actually meets. The successes were fine, and every
failure was prose or nothing. A refused `run` printed an empty stdout
beside the `check` verdict a caller could already parse, a bad line and
a missing config printed nothing at all, and a timeout was the sharp
one: it dumped the command's partial streams raw onto stdout and
stderr, so the one caller who'd asked for a document got output no
parser could read. The guide even documented the gap as a feature,
saying a wrapper failure emits no result object.

The survey picked this slice rather than the residue list. Across 616
local branches with a commit since Dec 18, herdr-run's code, docs and skill
have no overlapping branch at all. Its only neighbours are three routing
branches in the cross differential, which this slice doesn't touch, and
one environment fix in the CLI test file, well away from the assertions
here; that test file had to move anyway, since it pinned the empty
stdout this slice exists to remove. Agent-usage still drags a version copy into a busy manifest and
lock, the planner and wrkviz overlap the gh-identity work, and that's
why this doesn't go near identity. Farmd and agentctl aren't touched
either. The shared root changelog and the Rust lockfile are the only
files other lanes also hold, which is true of every slice.

This isn't the allowlist review, and it shouldn't be read as one. The
plan wants the classifier's refusals, audit records and credential
handling reviewed as a boundary; this slice changes none of them, and
the allowlist, config, client, runner and session code are byte-identical
on both sides. What it does take from that paragraph is the help: the top
level now says cooperative rail, human-only policy file and audit record
before a reader meets a refusal.

The number is surveyed. Across 2,102 refs, issue files that have ever
existed in reachable history run through 3386, with 3380 held by an
uncommitted worktree, and none of the 559 worktrees carries a 3387 file.
The survey is local, so a claim none of those sources holds means the
lane takes the next absent number instead.

# Design

- One document, `herdr-run-error/v1`, carries `command`, `error` and
  `exit_code`, and the same words still go to stderr at the same exit
  code. It covers a bad command line at 2, a refused run at 77, a busy
  or unavailable pane, a configuration failure, and whatever a working
  subcommand raises on its way out, in both editions. A caller branches
  on the schema instead of discovering that a wrapped command can also
  exit 77.
- A timeout carries `partial_stdout`, `partial_stderr` and `spool_dir`
  inside that document. Dropping the partial streams would read as a run
  that produced nothing, which is the defect the raw printing existed to
  prevent, and text mode still prints them raw on their own streams.
- Only the exact `--json` in the global prefix counts, because that's the
  only spelling the parser accepts as the global option. A `--json`
  after the subcommand earns nothing, and `--json=x` is a usage error
  rather than a request. The scan skips a value only where the parser
  would take one, so `--config check --json config` names `config` while
  `--config --json config` still sees the flag the parser refused to
  swallow as a missing value. Only a known subcommand or `--` ends the
  prefix, and the scan passes over every unknown word, since
  `--bogus --json check` asked just as plainly and so did the value a
  misplaced `run` option brought with it in `--cwd /tmp --json run ...`.
  Guessing that `/tmp` belonged to `--cwd` would break the value rule
  above, so the scan doesn't: an empty token and a name that isn't a
  command are unknown words too, `frobnicate --json` answers a document
  with `command: null`, and `frobnicate check --json` still earns
  nothing, because a known subcommand ends the prefix even on a line
  that was already bad. Rust scans bytes, so a word that isn't UTF-8 is
  one more unknown word and can't hide the request from either side of
  the flag.
- Outcomes that already had a document keep it exactly. A refused
  `check` is still its verdict with an empty stderr, a `target` that
  isn't ready still prints its ids at 75, and `config`, `reap`, `sweep`,
  the dry run and the completed run haven't moved a field. `net-doctor`
  and the guides still refuse `--json`, because a human diagnosis isn't
  a document and inventing one here would be its own design; the refusal
  itself now answers as one. Help and `--version` stay text, and a
  stdout that can't be written gets no document, since there's nowhere
  left to put one.

What's left stays left, and it's worth naming. The allowlist and
credential boundary review is the plan's real herdr-run work and this
slice doesn't claim it. There's no `-C`, because where herdr-run stands
decides which policy judges a command, and moving that anchor deserves
its own review rather than riding here. There's no `adv` either, since
eleven commands don't hide the daily ones, and `net-doctor` getting a
real document, `init --dry-run` and the empty `--agent=` that quietly
falls back to the environment are all still open.

# Acceptance Criteria

A shared golden corpus pins the scan in both editions — value flags,
inline spellings, `--`, unknown and empty words before and after the
flag, the misplaced `run` options with their values, and the designed
stops behind a bad word — with the non-UTF-8-first case in Rust's own
byte test, since bad bytes can't ride in the corpus. Python drives
`main` end to end over a refused run, bad
lines, the blind refusal, a missing config, a refused check that must
not move, and a timeout whose partial output would have broken the
parse, with text mode asserted beside each. The farm still owes the
Rust compile, clippy, the cross differential and the selected
validation, and a gate in position comes after that.
