---
title: 'parallel-experiment-runner-cli: --json is the whole of stdout, and a bad cap no longer runs uncapped'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- parallel-experiment-runner
- cli
created_at: 2026-12-23T04:39:29+00:00
updated_at: 2026-12-23T04:39:29+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next CLI slice after #3369
change-classify-cli, and it's the smallest one left that's disjoint from
everything in flight. I measured that rather than assuming it: of 577 local
branches with a commit since Dec 18, none touches the runner, its tests or
its guides, and dagrun's two slices don't touch it either. farmd is frozen,
so nothing here goes near it. `tick-hub` and `agent-usage` are the other
small names in the plan, and neither is smaller in practice, since one has
nine hand-parsed commands in Rust and the other polls providers for
credentials somebody owns. `run-agent-prompt` still isn't conformance,
because it spends tokens and its answer is the product, so what its `--json`
should carry stays a design question.

A recount at the pinned base found the familiar shape with one sharper edge.
`--format json` existed on both commands and was honest on neither. A plan
accepted it and printed prose anyway, while a sweep printed its own progress
in front of the document, and that's only the part this tool owns: dagrun's
cgroup bring-up prints its re-exec to stdout, the scheduler writes its status
lines there, and its leftover reaper does the same. A contained `--format
json` sweep therefore wasn't machine readable at all. Refusals left a script
parsing stderr, `userguide` wasn't a command, and no help screen said what
the exit codes mean.

The sharper edge is the caps. `dagrun.parse_size` answers None for a size it
can't read, and None is also how an omitted cap reads, so `--memory bogus`
planned happily at full width and would have run every worker with no memory
cap at all. The disk reserve did the same, a lane size read as zero, and a
memory reserve that didn't parse read as zero too, which quietly drops the
memory somebody asked to keep outside the lane. A hit regex compiled only
when a finished round was classified, so a bad one failed after the workers
had run, and the sweep established containment before it read its spec, which
meant a bad spec on a host without a scope answered exit 3 about containment
rather than exit 2 about the line. A lane the model refuses reached the
caller as a traceback. A spec file dropped its caps through the same hole, which a cold
review caught after the first draft had closed only the flags, so this slice finishes both
doors rather than the one it started with. The reader answered None for anything that
wasn't a number, so `"memory_bytes": "4G"` copied across from `--memory`, or a number
somebody merely quoted in JSON, planned happily with no memory cap, no CPU budget and no
PID cap, while an envelope that wasn't a mapping became `{}` and an unknown field name was
ignored. Booleans went the other way, since `true` became a one-byte cap, a fraction
truncated, and `"cpu_cores": null` reached `int(None)` and answered a traceback with an
empty stdout under `--json`.

The number is surveyed rather than inherited. Across 2,033 refs, issue files
that have ever existed in reachable history run through 3375, with #3370
topic-subcoordinators and #3371 project-box-launch-loses-process in one
worktree, 3372 through 3374 held by the Eden teardown lane, and #3375
podman-store-surfacing in another. Main itself stops well short of those,
which is easy to miss if you read only main, and no worktree of the 521
carries a 3376 file. The survey is local by construction, so if an in-flight
claim exists that none of those sources holds, the lane takes the next absent
number instead.

# Design

- `--json` stands before or after either command, and stdout carries one
  document and nothing else. Getting there needed more than moving this
  tool's progress lines, because the sweep's other stdout writers belong to
  dagrun. Pointing Python's stdout at stderr for the boxing and the sweep
  covers all of them without reaching into dagrun, and it survives the
  re-exec for a simple reason: the inner process parses the same line and
  makes the same choice before it prints anything. A file-descriptor
  redirect couldn't do that, since the exec would inherit it and lose the
  real stdout the document needs. Workers already redirect their own streams
  to their logs and dagrun pipes its steps, so nothing in that window is a
  child's output. Text mode keeps every line where it was.
- The established shape doesn't move, and the new documents carry a version.
  The sweep keeps its exact keys, wrapper and schema included as an absence,
  because `--format json` already spelled that document. A plan prints
  `parallel-experiment-runner-plan-round/v1` with the width, the limiting
  dimension, the slot counts and the first round's seeds and steps. It
  doesn't use dagrun's canonical graph, because that would also carry each
  worker's command and environment, which the text drawing never showed, and
  a format flag shouldn't widen what a plan gives away. A box too small for
  one worker stays a plan at exit 0, and a sweep with breaches stays the
  sweep at exit 1, since both are the answer the caller asked for.
- Every refusal under `--json` prints one
  `parallel-experiment-runner-error/v1` document, with the words still on
  stderr. Argparse raises some of these itself, subparsers included, so the
  parser class answers the same document at exit 2 and then prints its own
  usage. Containment needed its message returned rather than printed where
  it happened, because the CLI can't recover words from a stream somebody
  else wrote to; the public `resolve_cgroup_manager` still prints them
  exactly as before. Only the exact `--json` or `--format json` before the
  workload earns a document. The prescan skips a value flag's value and stops
  at `--` or at the first bare word behind the command, so a workload's own
  `--json` stays the workload's and `--name --json` doesn't ask for one.
  Unexpected failures get no document.
- Breaking, as a minor below 1.0: a line the runner can't honour refuses at
  exit 2 before anything is boxed. Sizes refuse by name, and a spec file's
  whole envelope refuses with them: the six fields are a closed set it has to
  spell as a mapping, each limit refuses by field name unless it's an integer,
  and an integral float such as `4e9` still passes because the old reader
  accepted it, while omitted and `null` stay unset and a null `cpu_cores`
  takes the default rather than a traceback. A malformed YAML spec refuses
  like a malformed JSON one, since `yaml.YAMLError` is neither `ValueError`
  nor `OSError` and would otherwise escape the document, an empty `--spec ''`
  names no file, and a detached report path that's already there, or that two
  seeds would share, refuses here in the execution boundary's own words while
  that boundary keeps checking it for programmatic callers. A hit regex
  compiles up front from a flag or a spec file, `--max-concurrency` takes at
  least 1, and a refused lane answers 2 instead of a traceback. Two lines that say
  two things refuse as well, because both used to do half the work quietly.
  `--spec` beside a workload after `--` ran the file's command while dropping
  yours, and `--userguide` beside a command won over the command after it, so
  a sweep spelled that way printed the guide and ran nothing. The spec still
  overrides inline flags, since its help says so and nobody is surprised by
  a documented override. Nobody in this repository spells either refused
  form, and the containment, calibration, profile and exit-code meanings
  don't change.
- There's no `adv`, no discovery and no `run --dry-run`, and each absence
  gets its reason in the help. Two working commands don't hide the daily one,
  no marker a walk up from the current directory could trust names a spec
  file, and `plan-round` already is the dry run, though it uses the declared
  caps and so can't promise the widths a calibration ramp will measure.
  `userguide` becomes a command, `--format` and `--userguide` stay hidden
  aliases for a release cycle, and the help now says what 0, 1, 2 and 3 mean
  where they're returned. Residue stays where the plan puts it: `tick-hub`,
  `agent-usage`, `pr-landing-planner`, `herdr-run`, `gh-paced`, `wrkviz`,
  vibe-talk's command line and the merge queue, beside `local-ci-hub`, whose
  editions still don't mirror each other and which isn't disjoint in any case.

# Acceptance Criteria

The tests drive `main()` and parse stdout once, whole, so one stray line
fails them. They pin the plan document's exact keys in every spelling, a box
too small at exit 0, and a spec whose environment doesn't reach the document.
Live capacity is pinned rather than sampled, because a width a hot host
feels like giving isn't a contract. For a sweep, boxing and the run are
stood in for by functions that talk on stdout the way the real ones do, which
proves the CLI's stream choice and the sweep's exact keys at exit 1, with text
mode checked beside it so the redirect can't quietly become the default.
Refusals cover every size flag by name and every spec limit by field, with the
quoted, boolean, fractional, non-mapping and unknown-field shapes beside the
omitted, null and integral-float limits that still pass, a malformed YAML spec
stood in for by its exception class, since PyYAML isn't installed everywhere
this suite runs, an empty `--spec`, a detached report already there, a regex
from a flag and from a file,
the ceiling, the lane, the spec contradictions, the guide contradictions,
containment at 3, and argparse's own unknown flag, invalid choice, bad int
and missing value, each with its needle in the document and on stderr. A bad
line also has to fail without the boxing being called at all. The same lines
without the exact flag leave stdout empty, a workload's own `--json` stays
text behind `--` and behind a bare remainder alike, help and version stay
text, no help screen names a hidden alias, and the prescan's hand-maintained
flag sets are compared against the parser itself, so a new flag fails a test
instead of quietly costing a broken line its document.

No cgroup was established locally, so containment itself isn't proven here
and the re-exec is reasoned from the code rather than observed: the outer
process redirects before bring-up prints anything, and the inner one parses
the same argv. The farm's selected validation is the real proof, the gate in
position is owed after it, and nothing outside the runner, its tests, its
guides and its skill is touched.
