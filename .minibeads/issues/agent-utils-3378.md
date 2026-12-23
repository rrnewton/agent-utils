---
title: 'run-agent-prompt-cli: --json carries the answer and who produced it, and the line is judged before anything spends tokens'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- run-agent-prompt
- cli
created_at: 2026-12-23T06:10:15+00:00
updated_at: 2026-12-23T06:10:15+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next CLI slice after #3377
gh-paced-cli, and the survey changed the answer the earlier slices kept
giving. Those slices left `run-agent-prompt` aside because it spends
tokens and its answer is the product, so what `--json` should carry
stayed a design question. Repeating that didn't make it any larger,
though, and it's the smallest tool left that's genuinely disjoint. I
measured every component in `validation/components.json` against 588
local branches with a commit since Dec 18 rather than inheriting the
residue list: `agent-usage`, the planner, `run-agent-prompt` and
`tick-hub` are the four with no overlapping branch at all, and of those
`agent-usage` drags a version copy in a large in-flight tool's manifest
and lock (twelve recent branches touch that manifest), the planner
selects the merge queue behind it and keeps two editions, and
`tick-hub` keeps two edited editions of nine commands with a
line-oriented report. `build-stamp` is also untouched, but fourteen
components depend on it, so touching it selects most of the repository.
farmd is frozen, so nothing here goes near it, and the tests have always
run over fake harness executables, which means the conformance cases
don't spend anything either.

The design question turns out to have a caller already answering half of
it. A recovery caller in this repository reads the bare answer on stdout
and then scrapes the stderr attempt lines to learn which profile or
harness produced it, because that's the only place the identity lives.
So `--json` shouldn't invent a report, and it mustn't wrap the answer in
something that loses it. It should carry the answer exactly as the
harness gave it, beside the attempts the tool already records, while
text mode keeps the contract its callers parse.

A probe over fake harnesses at the pinned base found the familiar gaps
and two sharper ones, both of which cost a real call. A directory where
`--log-file` belongs raised after the winning attempt had already
answered, with stdout empty, because the log opened per attempt and
only when there was something to write; an empty `--muse-command` read
as an omitted one and ran the real harness, which the probe observed
rather than inferred. Beside those, `--total-timeout nan` disabled the
chain deadline silently, since no comparison against NaN is true, and
`inf` did the same on either timeout. A typo in the config read as an
omitted pin, so the chain ran the default model somebody thought they'd
replaced, although a profile file had always refused unknown keys.
`--profile` without a profile file selected nothing and ran anyway,
`--only` beside a profile file was quietly ignored, a command line that
didn't parse and a prompt that wasn't UTF-8 both raised a traceback, and
`--cwd` was checked after stdin had been consumed. Argparse printed
`--help` and `--version` the moment it met them, so `--help --bogus`
succeeded on half a line, while `--userguide` beside a prompt run won
over the run after it. Two profiles on one harness also shared the
workspace, prompt file and last-message file, although the guide
promises each attempt its own.

The number is surveyed rather than inherited. Across 2,054 refs, issue
files that have ever existed in reachable history run through #3377
gh-paced-cli, and none of the 532 worktrees carries a 3378 file. The
survey is local by construction, so if an in-flight claim exists that
none of those sources holds, the lane takes the next absent number
instead.

# Design

- `--json` carries the product, and text keeps its contract. Stdout holds one
  `run-agent-prompt-answer/v1` document and nothing else: the answer
  verbatim — text mode adds a trailing newline when one is missing, so
  the document is where the exact answer lives — beside an `attempts`
  list whose records are the JSONL log's, minus its `event` key, from
  the same function so the two can't drift. Every harness failing is
  the result the caller asked for rather than a refused line, so exit
  69 keeps that document with a null answer instead of discarding the
  attempts behind an error. What text keeps is the contract a recovery
  caller depends on — the bare answer, the answered attempt line it
  reads, and the attempt lines' shape — though not every byte: a spawn
  error now records the model it would have run where it recorded
  `unknown`, a deadline-skipped attempt records its own model and
  effort, and a failing log adds lines of its own. The prompt and
  raw harness output appear in no document, exactly as they appear in
  no log: raw harness stderr can carry prompt fragments, and the answer
  is the one thing the caller asked stdout for in either mode.
- A refusal prints one `run-agent-prompt-error/v1` document at 2, with
  the words still on stderr. Argparse raises some of these itself, so
  the parser class answers the same document. Only the exact `--json`
  before `--` earns one, and the prescan skips a value flag's value, so
  `--json=true`, `--muse-model --json` and a model spelled
  `quickstart` all stay what they were; an abbreviation that parses
  still answers the document. `command` is null for the prompt run,
  which has no command word, and names a guide, `help` or `version`
  when the line spells one. A signal prints no document and leaves
  stdout empty at 129, 130 or 143, since cleanup after an interrupt
  isn't a result, and an unexpected failure gets none either.
- Breaking, as a minor below 1.0: the line is judged before the prompt
  is read, and the log file opens before stdin is consumed or the
  chain starts (a repeatable prompt file reads first, so a missing
  one creates no log). Timeouts have to be finite
  and positive, an empty model, effort, command or path refuses rather
  than meaning the default, every supplied command line parses up front
  and refuses by flag name, `--profile` needs `--profile-file`, `--only`
  refuses beside one, `--cwd` is checked before stdin, the config's
  keys are a closed set, and a prompt that isn't UTF-8 refuses like a
  missing one. The guides, `--help` and `--version` stand alone. A log
  path that can't open refuses at 2 before the chain, while a write
  that still fails mid-chain — a disk filling under a running chain —
  is named on stderr and the answer is delivered anyway, because that
  attempt is already paid for; the close gets the same guard (a
  buffered writer retries the failed flush there, which used to
  discard the answer and keep the 69 document from printing), and
  the workspace cleanup gets its own, so neither skips the other.
  The prescan knows argparse's unique prefixes as well as the exact
  spellings, a dangling symlink at the default config refuses like a
  typo, a quoted empty command refuses at 2, and a Codex answer that
  isn't UTF-8 is a failed attempt rather than a crashed chain. The
  delta review found the config one layer deeper, and it was right:
  a default file behind a directory the process can't search makes
  `exists()` answer False, so the pinned model read as no config at
  all. The file opens first now, and only the open's own
  `FileNotFoundError` is missing. The same pass keeps the pinned
  model on a spawn error from an executable that won't exec, refuses
  whitespace profile names, models and efforts (a model spelled
  `" "` rode into the argv), lets argparse name an unknown or
  ambiguous option in front of a guide instead of blaming the guide,
  names help out of a short cluster, and gives a log whose last
  record a crash left partial its newline back, because appending
  onto that line lost this run's first record along with the old
  one. An empty prompt doesn't leave the empty log it created.
  Nobody in this repository spells a refused form: the recovery callers pass a prompt file, finite
  timeouts and sometimes a profile file with a profile name. An
  unsupported effort still falls through per harness instead of refusing
  the line, since the levels differ and a shared `ultra` is a real level
  for two of the three. A profile's command still wins over a command
  flag, which the guide now says, and a profile named twice still runs
  twice, in a workspace of its own each time. An attempt the deadline
  skips records the model and effort it would have run with, which the
  document would otherwise have carried wrongly. Refusals that can reach a recovery
  caller which passes no `--config` include a config typo, since the default
  file is read either way, a dangling or inaccessible default config,
  and a whitespace value in the profile file it passes; a malformed
  one already failed that chain, and a silently ignored pin is the
  worse of the two for a judgement nobody is watching.
- There's no `adv` tier, no discovery and no dry run, and each absence
  gets its reason in the help and the guide. One operation beside the
  guides hides nothing, a walk up from the current directory could let
  a checkout choose the config, profiles or credentials a judgement
  uses, and a dry run that doesn't call a harness can't say whether it
  will answer while one that does spends the tokens it exists to save.
  The harness argument lists, the environment allowlist, the timeout
  and process-group handling don't move, and the profile schema's
  keys don't either; whitespace just isn't a value in it any more.
  Residue stays where the plan puts it: `tick-hub`, `agent-usage` with
  its version copy, `pr-landing-planner`, `herdr-run`, `wrkviz`, the
  merge queue and vibe-talk's command line, beside gh-paced's security
  review of gh's whole surface.

# Acceptance Criteria

The tests drive `main()` over fake harness executables and parse stdout
once, whole, so one stray line fails them; no case calls a real harness.
They pin the document's exact keys with an answer that has no trailing
newline, the stderr lines and JSONL records beside it so neither can
drift, a null answer at 69 with a failed, an invalid-effort and an empty
attempt, the winning profile's name, two profiles on one harness in two
workspaces, a command flag filling a profile that names none, and a
skipped attempt's own model and effort. Refusals cover argparse's unknown
flag, missing value and invalid choice, `nan`, `inf`, zero and negative
timeouts, a profile without its file, empty values and paths, a command
line that doesn't parse for a harness that wouldn't have run, `--only`
beside profiles, a bad `--cwd`, config typos at both levels and a
whitespace pin, a prompt that isn't UTF-8, an empty prompt and a
directory as the log — each with exact keys, a needle checked in the
document and on stderr, and the fake harness asserted never to have run.
A refused line also leaves stdin unread, the guides, help and version
refuse their half-lines in both modes, only the exact flag earns a
document while an abbreviation that parses still works, a model spelled
like a guide is a model, a log whose flush and close both fail keeps both
endings through `main()` (workspace cleanup failing beside it), a log
directory leaves stdin unread while a missing prompt file creates no
log, abbreviations skip their values and name their guides, a dangling
or inaccessible default config and a quoted empty command refuse (the
inaccessible one beside a control showing a genuinely missing file
still runs), the delta residuals each pin their case -- a spawn error
keeping its model, a guide behind a broken option, whitespace
profiles, a partial log line and an empty prompt's log -- a binary Codex
answer fails its attempt, and the prescan's hand-maintained flag
sets are compared against
the parser itself, so a new flag fails a test instead of quietly costing
a broken line its document.

Locally the whole test file passes and mypy is clean over the package and
its tests, which for this tool is real evidence rather than a stand-in,
since its suite has never needed a live harness. What that doesn't prove
is the selected validation around it — packaging, the embedded guides,
the repository hygiene set — or the recovery callers in another
component, which aren't selected by these paths and whose contract the
tests pin from this side only. The farm's selected validation is the real
proof, the gate in position is owed after it, and nothing outside the
tool, its tests, its guides and the changelogs is touched.
