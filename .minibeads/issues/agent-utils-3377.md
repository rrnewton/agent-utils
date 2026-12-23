---
title: 'gh-paced-cli: status stops dropping failed accounts, and gh-paced''s own failures answer --json'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- gh-paced
- cli
created_at: 2026-12-23T05:25:14+00:00
updated_at: 2026-12-23T05:25:14+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next CLI slice after #3376
parallel-experiment-runner-cli, and gh-paced's own commands are the smallest
thing left that's genuinely disjoint once version copies count as overlap.
`agent-usage` has the smaller parser, but a minor bump there moves the path
dependency a large in-flight tool names, so it isn't disjoint in practice.
`tick-hub` keeps two edited editions and a line-oriented report whose JSON is a
design question, `pr-landing-planner` selects the merge queue behind it, and
`run-agent-prompt` still spends tokens with its answer as the product. I measured
the overlap rather than assuming it: of 583 local branches with a commit since
Dec 18, none touches gh-paced or its guides, it has no reverse dependency, and
the tools that call it spell the paced line rather than `status` or `classify`.
farmd is frozen, so nothing here goes near it.

The slice covers gh-paced's own commands and says so plainly, because the plan
asks for more. Sampling gh's whole surface against the classifier, the content
guard, the audit records and credential handling is a security review of 17,000
lines, and it shouldn't ride along with conformance or borrow its evidence. What
this does is the first slice the plan's sequencing names for every tool — help and
`--json`, with no names changed — over `status`, `classify`, the guides and help.
The paced call's classifier, budgets, guard, allowlist matching, audit log and
protocol argument lists don't move at all.

A recount at the pinned base found two hand-parsed reports that already answered
`--json`, plus the familiar gaps around them. The flag only worked after the
command, and every failure left a script parsing standard error: the parser's
unknown argument, a missing account, a bad configuration and an unusable state
directory alike. The sharper edge is a damaged account. `status --json` for one
answered `null`, and `status --all --json` quietly dropped it, leaving an array
that looked complete — from the one command people run while everything else is
stuck. Text went further and claimed there was no account state when every
account had failed. The listing in front of the reports had the same habit, since
it turned any state directory it couldn't read into no accounts at all, so a
regular file standing where the directory belongs earned a complete-looking `[]`
at status 0 from `--all` while the same directory named for one account correctly
failed. Beside it, an account with only a cooldown file didn't appear, although
that record is the one designed to survive a damaged state file, and a dangling
symbolic link read as missing and reported fresh full budgets. The line wasn't
judged first either, since `status --all
--account NAME` read the configuration before it noticed the contradiction, so a
bad configuration turned a usage error at 64 into a configuration error at 78.
An explicit empty `--admin-allow-file` was filtered out before it could replace
anything, which left the environment's or the default allowlist in force for a
caller who'd named none. The guides, help and `--version` printed the moment the
parser met them, so `--version --bogus`, `quickstart --json` and `status --help
--all` all succeeded on half a line.

The number is surveyed rather than inherited. Across 2,045 refs, issue files that
have ever existed in reachable history run through #3376
parallel-experiment-runner-cli, and none of the 528 worktrees carries a 3377
file. The survey is local by construction, so if an in-flight claim exists that
none of those sources holds, the lane takes the next absent number instead.

# Design

- `--json` belongs to the reports gh-paced owns, and the established shapes don't
  move. It stands before or after `status` and `classify`, before `--` in the
  second case. One account keeps its object, `--all` keeps its array, and a
  classification keeps its eight keys with a named refusal still in the report at
  status 0, because callers already read all three and a cleanup shouldn't move a
  shape to look tidy. The new document is the one that carries a version:
  `gh-paced-error/v1`, with `command`, `error` and `exit_code`, and the words
  still on standard error. `command` is null when the line never named one of
  gh-paced's own commands, which covers a paced line refused before gh starts,
  and `--help` and `--version` name themselves alike. Status `--all` stays
  partial on purpose. It keeps every account it could read and puts the error
  document where a failed account stands, in account order, at 78, because
  throwing away good budgets over one damaged file would make the diagnostic
  worse exactly when somebody needs it. A directory that can't be listed isn't
  partial, though, since there are no account positions to be partial about: a
  missing one keeps the established empty answer, because status creates
  nothing, and anything else that stops the listing, a failed entry included, is
  the one error at 78, which is the shape the alias extensions already had. The
  listing counts a state or a cooldown file, so a pause on its own shows its
  account, and a dangling symbolic link counts as unusable rather than missing
  on the display path, while a paced call's recovery doesn't move.
- A paced call refuses `--json` before `--`, and that boundary is the design
  rather than an omission. That call's standard output is gh's alone, credentials
  gh prints included, so gh-paced must never put a document there once gh may
  have started. Refusing the flag during parsing is what keeps the promise
  simple: a valid paced line never asks for JSON, its runtime failures keep their
  established streams and statuses, and the error document for the refusal itself
  can't mix with output that doesn't exist yet. Only the exact flag before the
  first `--` earns a document, and the scan skips a value flag's value, so gh's
  `--json state`, `--json=true` and `--account --json` all stay what they were.
  Which flags take a value depends on the command the line names, because
  `--real-gh` isn't status's to spend a word on and `status --real-gh --json`
  shouldn't lose its document to a flag that doesn't belong there; the guides and
  help take no values, and a line naming no command is judged as a paced line.
  The scan reads `OsString`s, because a line that isn't UTF-8 is one of the
  failures it serves.
- Breaking, as a minor below 1.0: a line that says two things refuses before any
  file is read. `status --all --account NAME` is 64 even when the configuration
  is bad too, an explicit empty `--admin-allow-file` refuses in `classify` and on
  a paced line alike instead of leaving another allowlist in force, and the
  guides, help topics, command help and `--version` no longer print over
  arguments they don't take. `help status` and `help classify` now print those
  pages, the guides stay text and refuse the flag, and help and the version stay
  text beside it, since neither is a report. Nothing in this repository spells a
  refused form: the caller grep found tools that build the paced line, the tests,
  and the guides' own examples. An empty `$GH_PACED_ADMIN_ALLOW_FILE` still counts
  as unset, since only the flag names a file outright, and the help and the guide
  now say so instead of leaving it to be guessed. Repeated value flags keep
  whatever the parser did with them, and no arguments still prints the help at 64.
- There's no discovery, no `adv` tier and no dry run, and each absence gets its
  reason in the help. The account and the real `gh` are named outright or by
  environment variable, because a walk up from the current directory could let a
  checkout choose whose budgets and credentials a call uses. Two reports beside
  the guides don't hide the paced call, `classify` already is the dry run,
  `--drain` and `--edit-guard` keep the exact argument lists the programs that
  start them spell, and `gh-team` stays a drop-in `gh` with no options of its own.
  Residue stays where the plan puts it: sampling gh's surface against the
  classifier and the guard, beside `tick-hub`, `agent-usage` with its version
  copy, `pr-landing-planner`, `herdr-run`, `wrkviz`, the merge queue and
  `run-agent-prompt`'s open design question.

# Acceptance Criteria

The tests drive the real binary over planted state and configuration, and they
parse standard output once and whole, so one stray line fails them. They pin the
status object's exact keys on both sides of the command, the empty array, a
damaged account between two good ones in account order at 78, and text that
doesn't claim there's no state when everything failed. A regular file where the
state directory belongs is the one error at 78 in both spellings — that case
doesn't depend on who runs the suite, the way a `chmod 000` directory would —
while a missing directory stays empty and isn't created. A planted directory
beside them carries a cooldown on its own, both files for one account, lock and
audit files that aren't accounts, a directory named like a state file, and
dangling state and cooldown links, so the array has to keep the pause and name
each failure in its place. Failures cover the parser's unknown argument in
every flag position, a missing value, no account, a
bad login, command help beside options, a missing separator, an empty allowlist
in both places, a bad configuration that mustn't mask a usage error, an unusable
state directory, a value flag that doesn't belong to the command, an empty
allowlist variable, the guides and help topics, a paced line that must refuse
`--json` before gh starts, and a line that isn't UTF-8 — each with exact keys and
a needle checked in the document and on standard error. The same lines without
the exact flag leave standard output empty, gh's `--json` behind `--` stays gh's,
bare gh still classifies, and help and the version stay text. Unit tests cover
the scan and the command it blames directly.

No cargo ran here, so the Rust rests on rustfmt, a standalone compile and test run
of the extracted scan, listing and dangling-link rules against planted state
directories, and the light repository checks.
That's a real limit for this tool in particular, since its suite is the evidence
for pacing and nothing here re-proves it. The farm's selected validation is the
real proof, the gate in position is owed after it, and nothing outside gh-paced,
its guides and the changelogs is touched.
