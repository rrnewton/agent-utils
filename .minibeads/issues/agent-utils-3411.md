---
title: 'irq-survey-cli: the survey ranks the cores the allocator can pick, and --json carries the windows'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- dagrun
- cli
created_at: 2026-12-23T21:28:37+00:00
updated_at: 2026-12-23T21:28:37+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next disjoint light slice beside
#3405 check-cli-residue, #3406 embed-userguides-cli, #3407
agent-usage-cli, #3408 standalone-check-cli and #3409
dependency-check-cli, and it's one of the dagrun-shaped slices those
packets kept pricing at about the same cost. A fresh survey picked the
interrupt survey over its neighbours. Across 670 local branches with a
delta since Dec 18 the script has no overlapping branch at all, and
pricing the candidates with the real selector put this slice and the
examples check at 63 steps each once a new test file is registered, the
profile chart at 62 with its existing tests, and build-stamped at 158
through build-stamp's fourteen dependents. The chart's one step less
isn't worth what travels with it: 835 lines that write SVG and CSV
outputs, where the survey only measures and has no test file at all.
The headless drill belongs to agentctl, the log archive is
credential-adjacent, the PID namespace init is protocol rather than a
command line, `slot_root.py` is a library, and the Python and Rust
package checkers still carry their overlapping branches. Two shared
lines everyone touches ride along, the root changelog and the scripts
README, beside the component manifest, which has to learn the new test
file or selection would quietly miss it.

The lead finding came from running the tool the way the allocator
runs. `pick_least_busy_free_cores` ranks `sched_getaffinity`, but the
survey ranked every CPU in `/proc/interrupts`, so under an affinity of
two cores on a 316-CPU host `placement` still reported k=4, k=16 and
k=32 selections full of cores nobody could pick, and `drift` counted
hot cores outside the allowed set in its uniform-draw expectation.
That isn't a noisy version of the shipped comparison; it's a different
population. The windows themselves weren't judged either. A device
counter that reset and a CPU that left mid-window both read as exactly
zero, which is the quietest core on the machine and the one a ranking
hands out first, a `/proc/stat` reset produced a plausible idle
fraction of 0.5 from two negative deltas, and the architectural parser
skipped a bad count, let a duplicated CPU stand last, and counted the
ERR host total as a per-CPU row whenever its width happened to fit.
The report misread its own numbers, too: a median of zero answered
`>4x-median=0` on exactly the hosts where most CPUs are quiet and a
few carry everything, the 90th percentile of ten values was the
maximum, and placement called any nonzero hot column "not working",
including the honest case where every allowed core is hot. A negative
k sliced most of the host and reported a negative uniform
expectation, zero trials either printed an empty aggregate or traced
back, a NaN hot rate made nothing hot, no CPUs at all answered clean,
`--json` didn't parse, and the help named no default, unit or exit.

The number is surveyed rather than inherited, and surveyed again
before the commit: issue files in reachable history run through 3410
across 2,184 refs at the recheck, no commit message cites 3411, and
this worktree alone among 630 carried it. #3410 voice-relay-held-port took the number
before this slice started, so there's no collision to resolve. That
survey is local, so publication wants the same recheck.

# Design

- Placement and drift rank the allowed set, and distribution says
  which population it's describing. The survey takes its affinity at
  the start of every window, snapshots `/proc/stat` before
  `/proc/interrupts` at both ends the way the allocator does, and
  clamps k to the allowed set with the requested number still named.
  It carries no held set and no interrupt budget, since those belong
  to a particular reservation rather than to the ranking, and the help
  says so instead of claiming the allocator whole. Distribution keeps
  the host, because "is there a signal" is a host question, and names
  the allowed count beside it.
- A window whose population moved isn't a measurement, and this is the
  boundary worth pushing on. The CPU set and the interrupt rows have
  to match at both ends, identity included -- each row keeps its exact
  name, the fields trailing its counts and its counts by CPU, and ERR
  and MIS keep their totals -- no single counter of any of them can go
  backwards, `/proc/stat` has to describe every allowed core field by
  field at one width, and an allowed CPU the kernel files don't name
  fails by name. Judging totals wouldn't close this, which is the cold
  review's lead finding: a driver reloading a low-count IRQ resets one
  row while busy rows gain thousands in the same five-second window,
  so the per-CPU total rises and the reset published as an ordinary
  rate. User resetting behind a rising system, idle behind iowait and
  a row growing five fields to ten did the same in `/proc/stat`, while
  an IRQ number freed and reallocated, a shared IRQ gaining an action
  and ERR disappearing all passed a row that was only its name. The
  rates still come from the totals, with those checks as a belt beside
  the per-counter judgement; order isn't identity, so rows and CPUs in
  another order still measure by CPU rather than by position. The
  allocator rightly degrades on those windows, ranking a missing
  rate last, because it still has to place work; a survey that
  borrowed the fallback would publish an aggregate over populations
  nobody chose, so it refuses at exit 1 and tells you to run it
  again. Interrupt rows can appear under driver churn, which
  means a long window on a busy host may need that rerun, and so
  may a shared IRQ gaining an action during one. I judged that
  cheaper than silently pricing interrupts whose row arrived
  halfway through.
- The parsers judge what a fallback skips. Device totals still come
  from the allocator's own `parse_device_irq_counts`, and the numeric
  rows the survey kept have to sum to them CPU by CPU, which is what
  makes not drifting structural rather than two classifications
  staying in step by hand. Row names are ASCII, because the allocator's
  `isdigit()` accepts another script's digits where the survey called
  those rows architectural, so one row landed in both totals; the Rust
  allocator is ASCII-only there too, and names are quoted in refusals
  so an escape in one doesn't reach the terminal raw. The header, the
  rows and every count otherwise have to be the shapes the kernel
  writes: unique CPUs and rows, unsigned counters, enough fields for
  the header, at least one device row, one width for every `/proc/stat`
  row, and ERR and MIS kept out by name rather than by width. No
  architectural rows is missing rather than zero. A window
  too short for a jiffy tick keeps the allocator's idle of 1.0,
  because changing that would stop the comparison being its ranking.
- The text keeps its shape and gains the denominators it was missing:
  allowed beside cpus, the elapsed time actually measured beside the
  window somebody asked for, n/a where a zero median has no 4x line,
  nearest-rank percentiles, ties broken by CPU id, and `unavoidable`
  counting the hot cores no ranking of the allowed set could have
  left out. `--json` works before or after the command and prints one
  `irq-survey/v1` document with the rates, selections, hot cores and
  elapsed times behind the aggregates. A failure answers one
  `irq-survey-error/v1` document carrying the same words stderr got,
  usage errors included, and only the exact flag before `--` earns
  that document for a line the parser refuses itself. The message
  takes one escape pass rather than two, since a second one treated
  the first pass's escapes as literal text naming an escape and the
  three spellings the helper keeps apart diverged exactly where the
  promise gets tested; a success document still takes its own pass.
- A bad line samples nothing. The window is a positive finite number
  of seconds, slept in pieces so a finite window Python won't sleep in
  one go isn't a crash, trials and k are at least 1, and the hot rate
  is finite and zero or more, with each command refusing the other
  commands' flags. Exit 0 means the windows held still and the report
  was written; exit 1 means the host didn't offer a window the survey
  may report, with no aggregate printed; a bad command line and an
  unwritable stdout are exit 2, the help included; an interrupt is
  130. There's no `adv` and no `-C`, because three questions about one
  host don't need a tier or a project.

What's left stays recorded, some of it deliberately. The survey still
can't see a held set or an interrupt budget, so its placement numbers
describe the ranking before a reservation narrows it, and the
allocator's own fallback for an unmeasured core stays covered by the
allocator's tests rather than by a live window here. The affinity is
read once, at the start of each window, so a change during the last
window isn't seen; the allocator also takes its allowed set before it
samples, so the survey describes the set the allocator would have
ranked, and the between-windows check still keeps an aggregate from
mixing two of those sets, though it runs after every trial has
sampled, which is annoying on a long survey rather than wrong.
`/proc/stat` is judged field by field for the allowed cores being
ranked, while garbage that isn't a `cpuN` row is ignored and fields
past the tenth are summed the way the allocator sums them;
distribution never reads that file at all, which is right for the
question it answers. The command line also keeps Python's number
spellings -- `1_0`, another script's digits, `5e-324`, a very long k
that clamps -- because none of them samples anything unintended. The
examples check and the profile chart are the next dagrun-shaped
slices at about the same price, and the package checks still owe
their exit codes.

# Acceptance Criteria

Synthetic snapshots drive every measurement, because a live host can't
offer a tiny affinity set, a resetting counter or a CPU leaving
mid-window on demand, and no case sleeps for a window it names: the
distribution document and text describing one window with a zero
median and tied hottest cores, missing architectural rows, placement
ranking only two hot allowed cores beside a quiet host with the floor
named, drift clamping k and ignoring hot cores nobody was offered, a
changed allowed set refusing the aggregate, every bad number refusing
before any sampling, the help naming defaults, units, exits and
examples, both parsers refusing what they can't judge, a resetting
row covered by a second row in each class beside a reused IRQ number,
a shared IRQ gaining and losing an action and host totals that leave,
arrive or go backwards, rows and CPUs in another order still measuring
by CPU, stat fields resetting behind their sums and a row changing
width either way, a row name in another script's digits and device
totals that don't match the numeric rows, the ranking and snapshot
order matching the allocator, measurement failures and interrupts
keeping their exits, a FIFO and bad UTF-8 in place of a kernel file,
closed stdout, an abbreviation the parser finished, and the error
document compared against stderr itself for a raw byte and the two
literal escapes naming one. All sixteen original cases failed on the
original code first, and the five the cold review changed failed on
the reviewed tip before their fixes. Strict mypy covers the touched
Python and the light checkers are clean. The live host also ran all
three commands under a two-core affinity, which is the case that found
the lead bug, but the selected plan itself is still the farm's, and a
gate in position is owed after it. No tool version moves, because this
is a repository script rather than shipped dagrun code, and the
commit's No-Version-Bump trailer says so for the checker, which sees
dagrun's source prefixes move.
