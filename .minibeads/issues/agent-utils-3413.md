---
title: 'profile-chart-cli: both outputs land together, and --json carries the points'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- dagrun
- cli
created_at: 2026-12-23T22:14:43+00:00
updated_at: 2026-12-23T22:14:43+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next disjoint light slice beside
#3405 check-cli-residue, #3406 embed-userguides-cli, #3407
agent-usage-cli, #3408 standalone-check-cli, #3409
dependency-check-cli and #3411 irq-survey-cli, and it's the chart the
last two packets kept pricing and passing over. A fresh survey picked
it this time rather than inheriting it. Across 672 local branches with
a delta since Dec 18 the script and its existing test file have no
overlapping branch at all, and pricing the candidates with the real
selector put this slice at 62 steps, the examples check at 63 once a
new test file is registered, the PID namespace init at 70 and
build-stamped at 158 through build-stamp's fourteen dependents. The
namespace init is protocol rather than a command line, `slot_root.py`
is a library, the headless drill belongs to agentctl, the log archive
is credential-adjacent, and the package checkers still carry their
overlapping branches. Two shared lines everyone touches ride along,
the root changelog and the scripts README, and the component manifest
doesn't move because the test file already stands in it.

The lead finding isn't the drawing. It's what a bad line could destroy
at exit 0. The chart loaded its model and happily wrote the SVG over
it, symlink and all, because nothing compared the paths it was given;
a `--csv-out` naming the SVG simply won, leaving CSV text in a file
called `.svg`; and a CSV directory that didn't exist stopped the run
with the new SVG already in place, so the pair on disk described two
different runs and neither said so. A FIFO on either side hung the
process instead of refusing, a duplicated `--step` or `--output` let
the last one win in silence, every failure a caller could meet --
missing input, bad data, unwritable output -- was exit 2 beside a bad
command line, and `--json` didn't parse at all.

The data wasn't judged as closely as the renderer's own docstring
suggested, either. A sweep tail could repeat a fixed column name, and
`DictReader` let that later `step` shadow the validated one, so the
chart selected rows by a column nobody had checked and then reported
the real step as missing. Rows with extra cells passed, a repeated
JSON key stood last, non-UTF-8 traced back, and magnitudes the
producers never write reached the renderer whole: a speedup of 1e308
published `inf` coordinates, CPU work of 1e-308 seconds at the
baseline made the growth beside it `inf` in both outputs, and huge
widths, peaks and thread counts arrived as an OverflowError. A step
carrying a control character produced an SVG no XML parser would
open, also at exit 0.

The number is surveyed rather than inherited, and surveyed again
before the commit: issue files in reachable history run through 3412
across 2,189 refs at the recheck, no commit message cites 3413, and
no worktree among 635 carried it before this one. #3412
agentctl-muse-settings-notice took the number before this slice
started. That survey is local, so publication wants the same recheck.

# Design

- Both outputs land together or not at all, and this is the boundary
  worth pushing on. The input is judged and the chart rendered in
  memory first, each output is staged complete in its own directory
  beside a hard link to what it replaces, and only then do the
  renames happen, with every destination rechecked against what the
  preflight judged. Two renames can't be one atomic step, and the
  code doesn't pretend otherwise: a failure between them puts the
  first one back, every output goes to the restore attempt because
  an interrupt can arrive after a rename's syscall, and a rollback
  that itself fails names the partial state and the backup it left
  rather than reporting an ordinary failure. An interrupt keeps that promise
  wherever it lands, which the first version didn't: a signal in the
  rollback or in the cleanup after a landed chart reached a handler
  that said nothing was written, and one in the document write left
  as a traceback. Each step now judges the destinations by inode, so
  a rename interrupted before its syscall reads as a file already as
  it was -- renaming its backup onto it would be a no-op that left
  the backup behind -- and a signal just after a syscall reads as
  the work that syscall did. The delta review then caught the same
  window in the bookkeeping between the syscalls, where a cleared
  flag, a late append and a boolean in `main` each stood in for the
  filesystem and went stale, so no handler consults a record of how
  far the work got any more. An interrupt that escapes the handling
  itself -- in the restore after a refused rename, in the final
  cleanup, or while an ordinary failure is being reported -- gets
  the staged outputs judged afresh by inode instead, with whatever
  scratch is still present named beside them, and only a further
  signal during that reporting itself stays as a residual. Scratch
  names are recorded before the syscalls that create them, cleanup
  answers for each file separately, and whatever couldn't be
  removed is named beside the real state. A crash between the
  renames still leaves a mixed pair, since no directory sync here
  can make two files one transaction. A writer racing this one on purpose isn't in
  the model either; the rechecks catch a destination that moved while
  the chart was staging, nothing more.
- One file can't hold two roles, however the line spells it. Resolved
  paths catch `..`, a symlinked parent and a link to the input, while
  inodes catch a hard link, whose resolved path is its own. An output
  that's a symlink, a FIFO, a directory or a device refuses by name,
  because writing through a link and replacing the link itself are
  different surprises and the chart won't pick one; `/dev/null` goes
  with them, since a rename can't land there honestly. Inputs may
  still be symlinks. Missing output directories aren't created, which
  the README already promised, a name that spells a directory
  (`chart.svg/`, `chart.svg/.`) refuses on either side of the run
  rather than folding back to the file beside it, a file that's
  already there keeps its permission bits without the special bits a
  plain write would have cleared, a new one takes the umask's, and a
  hard link to some unrelated
  file keeps that file whole because the chart takes an inode of its
  own. Extended attributes and ACLs don't survive the rename, which
  is the usual price of publishing by rename.
- The parsers judge what the producers write. The fixed trace prefix
  still admits memory columns and a sweep tail behind it, but no
  column name may repeat or come up empty, every row carries exactly
  as many cells as the header, and blank lines stay ignorable. A
  repeated JSON key refuses, the JSON loader's own limits refuse by
  name too -- an integer past the conversion limit in an ignored
  field, or nesting the parser can't hold, used to traceback with no
  error document -- numbers are the plain decimal
  `scaling_model_to_json` and the trace sample write -- an exponent is
  fine for older files, while underscores, signs on integers, spaces
  and another script's digits aren't, trace numbers included, since
  only text cells trim and only an exactly empty numeric cell is
  missing -- and widths, counts and
  measurements keep the ranges their counters have. A derived ratio
  is judged finite in its own right, because two bounded measurements
  can still divide to `inf`, and the rows behind the CSV are built
  for every point even where the SVG's context panel doesn't draw
  that width. Only the selected series has to carry chartable text,
  so a neighbour's control character can't refuse a chart that
  doesn't draw it, and ordinary Unicode is a step name like any
  other.
- What the producers mean stays what it meant. The schema number
  isn't gated, since older sidecars chart today and nothing here
  learned a new schema; an interval whose counters reset names an
  interval without a core rate and stays uncharted rather than
  reading as zero; an interval longer than the elapsed time beside
  it still clamps to the start, because the two are rounded
  separately at six decimals and refusing that would refuse the
  producer's own rounding. The text form stays silent on success,
  because that's the shape its callers read.
- `--json` works before or after the command and prints one
  `dagrun-profile-chart/v1` document naming the input, the outputs
  and the exact points, taken from the same rows the CSV writes so
  the two can't drift. The rows alone didn't earn that claim while
  the CSV rendered floats with `.12g`: producer-shaped CPU work of
  8.001 and 10.123 divides to a growth twelve digits can't hold, so
  floats now use the shortest spelling that reads back as itself,
  which is what the JSON writer uses and what the SVG's data
  attributes carry too. An ordinary CSV does move bytes for it, an
  ideal speedup of `5` becoming `5.0`. A failure answers one
  `dagrun-profile-chart-error/v1` document carrying the same words
  stderr got, usage errors included, and only the exact flag before
  `--` earns that document for a line the parser refuses itself; an
  abbreviation the parser finished still runs. Exit 0 means the
  outputs the line named are the chart it asked for, exit 1 means the
  input, the data or an output couldn't be judged or written, a bad
  command line and an unwritable stdout are exit 2, the help
  included, and an interrupt is 130 saying what the outputs look
  like. Exit 1 also covers a chart that landed beside a backup that
  couldn't be removed, with that file named. A success whose JSON can't be
  written is that same exit 2 with the chart already landed, which
  the refusal says plainly enough by naming the document. There's no
  `adv` and no `-C`, because two charts over files the caller names
  don't need a tier or a project.

The examples check is the next dagrun-shaped slice at 63 steps, and
the package checks still owe their exit codes. Build-stamped stays
expensive for a reason that has nothing to do with its own lines, and
the profile report wrapper is a different question, since its
command line lives in shipped dagrun code rather than a repository
script.

# Acceptance Criteria

The committed cases cover the transaction and the judgement together,
beside the six that already pinned the drawing: both JSON documents
against the CSV they were published with, a silent success and an
abbreviation the parser finished, every bad line writing nothing, one
file in two roles spelled five ways, a staging failure leaving both
outputs as they were, a failure between the renames rolling the first
one back whether or not it existed before, a rollback that fails
naming the partial state and its backup, modes and the umask, a FIFO
and a link on both sides, the model judged before anything writes, a
trace suffix that can't shadow the fixed columns, text the SVG can't
carry beside a Unicode step that charts, the error document compared
against stderr itself for a raw byte and the two literal escapes
naming one, an interrupt, the help, and a closed stdout. A cold
review of the first version added six more, and they're the cases
that pin the real state: a signal in the rollback before and after
its syscall, in the cleanup after a landed chart, in the document
write with no second document after the partial one, before the
first rename and just after the staging open and the hard link,
beside a cleanup refusal, the loader's integer and nesting limits
with duplicate keys and non-finite constants keeping their own
words, CSV and JSON points compared float for float on both charts,
special mode bits and directory spellings, and trace numbers in
every numeric column against text that still trims. The delta
review's seven cases interrupt between the syscalls instead, by
tracing the script to the record after each rename, the final
cleanup and its own bookkeeping, the line after it returns, the
point where `main` learns the publish finished, and the restore's
bookkeeping after a refused rename, and all seven failed on the
reviewed tip first. A sweep past them interrupts every executed
line of the publish, restore, cleanup and reporting region across
success and failure scenarios alike, checking each claim against
the directory itself. Fourteen of
the fifteen new cases failed on the original code first; the mode case
passed there, because a plain write already kept a mode and took the
umask, so it's a preservation case rather than a fix. A probe past
the committed cases also held: bare filenames in different
directories, a destination swapped during staging, interrupts before
and after the second rename's syscall, a read-only directory and a
read-only file, a raw-byte path in the JSON, a 254-character output
name, and files written by the real producers -- `write_scaling_model`
and the scheduler's own trace sample, reset interval included --
charting cleanly. Strict mypy covers the touched Python and the light
checkers are clean, but the selected plan itself is still the farm's,
and a gate in position is owed after it. No tool version moves,
because this is a repository script rather than shipped dagrun code,
and the commit's No-Version-Bump trailer says so for the checker,
which sees dagrun's source prefixes move.
