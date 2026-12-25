---
title: 'cpu-footprint-cli: failed guest evidence fails, and the bandwidth scan stops being quadratic'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T03:16:08+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The CPU-footprint analyzer is the next
light CLI slice, and its lead finding is that the checker certified
failed evidence. The exact shape the guest writes when a barrier
times out — a `step_start` declaring eight workers, a `step_error`,
then `step_end` with `ok: false` and nobody observed — exited 0 with
`ok: true`, because nothing read the error, the flag or the declared
width. That matters beyond the command line: `cross/differential.py`
imports these functions and judges `ok` alone in its normalized
verdict, so anything this module dropped quietly was a green gate
nobody had measured.

Probing the old code over fixtures found the same habit everywhere.
An empty log passed `--max-steps 1`, ghost samples joined the CPU
union, and a sample stamped a second before its worker started was
clamped into bucket 0. A bandwidth series whose cgroup couldn't be
resolved still yielded `ok=true` beside another step's passing
series, since `ok=checkable and not violations` never looked at the
reasons, and appending an eight-core config after a violation turned
it green because the last config won. The pair scan was quadratic in
time and output too: 2,400 samples judged 2,646,150 windows in about
a second, while sixty hot samples printed 1,275 violations saying
one thing. On the line itself the checker opened files before judging
the bandwidth flags, so a FIFO hung a line whose slack was already
bad, abbreviations parsed, `--help --bogus` printed help, and
`--bucket-ms inf` traced back.

## The landing risk, stated plainly

Fail-closed bandwidth reasons could turn the live boxed differential
red if a real host produces a reason today, and checkability is now
judged for every series on its own, so a sampler too short to span
ten quota periods would do it too. The farm includes that
differential, but a red there won't arrive with the log in hand: the
differential runs in a temporary directory and its details omit
`bandwidth.reasons` and `stats.issues`. Whoever runs the farm should
expect that gap rather than a self-explaining red, and a rerun that
keeps the guest logs is what would say whether the host really
couldn't box a step the gate was certifying or a spelling this slice
judged too strictly needs widening. This slice doesn't take a fifth
path in that hot file to close the gap. Local evidence can't settle
it either, since nothing here ran a live cgroup; both of the boxed
case's samplers run well past ten periods, which is why the
per-series rule shouldn't hurt it.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather than
the repository alone. The real selector prices these four paths at 46
steps, with no version bump since `cross/` isn't tool code. The
wrkviz run stats were set aside because main is 0.1.6 while other
branches spend 0.2.0 through 0.9.1, so a `--json` feature there has
no clean minor, and the profile report prices at 65 with dagrun
overlap.

The number came from the survey starting at 3423. It covered 2,221
refs, 17,336 commit messages and 669 worktrees, beside 24,374
agentctl files in every queue state, 11,973 scratch notes and 22,063
lane directory names. #3423 strict-disk-cli was the only spent number
in the range, and #3424 appeared only where that slice said the next
survey wants it or later. Time had passed by the claim, so the cheap
recheck ran again at 10:07-10:08 PM ET on Dec 23 — local main still
7e3e3a1be34c, 24,434 agentctl files, nothing claiming 3424 — and the
claim went into the queues before any code changed. The next survey
wants #3425 or later, checked fresh.

## What changes

- Strict record shapes live at the file boundary. The guest writes
  one shape per event, so `load_events` takes distinct regular files,
  reads them with the guest's own 16 KiB record bound, and judges
  schema 1, known events, exact fields, types and ranges, duplicate
  keys, floats and non-finite numbers, nesting, surrogates and empty
  logs. Schema strictness stays out of `analyze` on purpose, because
  synthetic in-memory events carry no schema. The spellings a live
  log carries — barrier records, `cpu: -1`, null cgroup fields — are
  pinned by fixtures, and the existing guest tests still fork real
  workers through the new loader.
- The shared verdict fails on failed evidence. Recorded errors,
  `ok: false`, unclean worker statuses, present statuses naming pids
  that never worked, declared workers that never started (or started
  under the wrong indices), ghost and out-of-lifetime samples, and
  counters that ran backwards all become issues, while absent counts,
  statuses and flags stay tolerated for in-memory callers. A
  zero-length lifetime is live at its instant in both the buckets and
  the overlap count, where it used to pass `--max-steps 0`, and equal
  timestamps pair within an identity so file order can't invent
  issues or break a reused pid. Declared-width attribution uses the
  same half-open lifetime, so a clean same-name rerun starting at the
  exact handoff belongs to one step; a zero-length step beside a
  positive one starting at its instant stays genuinely ambiguous.
- Bandwidth reasons mean not ok, and checkability is judged per
  series. Every `(path, pid)` series that yields no qualifying window
  carries its own named reason -- a hot half-second, a singleton, a
  second sampler borrowing nothing from the first -- and a bounded
  config with no usable samples carries one too, because judging
  only whether anything at all checked left each of those at
  `ok=true` beside a passing series. `checkable` now says the
  evidence as a whole could be checked, while `checked_windows`
  still says how much of it was and a measured violation stays
  checkable. A cgroup path carrying two quotas is unusable rather
  than last-one-wins, wherever the config was read from, malformed config and stat records are named, read ordering
  and non-negativity are judged, and `cpu.max` takes only the
  kernel's spelling. The scan itself is exact without visiting every
  pair: remainders against the quota period separate the allowance
  inequality, so a segment tree gives the counts and the worst window
  while a hull gives the peak rate. `violations` now carries the
  worst window of each kind per series beside an exact
  `violating_windows`, and `checked_windows` didn't move. The tests
  keep the old pair scan as their reference and compare every field
  over seeded series with burst, slack and minimum-window edges.
- The whole line is judged before any file opens, in the shape #3423
  strict-disk-cli settled. Exact spellings, no repeats, help that
  can't hide a bad option, plain decimals of at most 18 digits with
  leading zeros counted (five thousand zeros used to traceback where
  the contract promises one error document, and the loader bounds a
  status pid key to the ten digits its maximum needs), a bucket width
  that converts exactly to nanoseconds, bandwidth flags judged
  whether or not the check runs, and `--json` naming the one document
  that already exists. Refusals print one `cpu-footprint-error/v1`
  document with the same words on stderr at exit 2. A measured
  violation and uncheckable bandwidth stay exit 1 together,
  deliberately, since neither is a pass and the JSON says which
  happened; an unwritable answer is also 1, and a signal blocked on
  any final document keeps 130 or 143.

## What deliberately didn't change

`load_events` returns the original record dicts and still raises
`OSError` or `ValueError`. `analyze`, `check_limits`,
`check_cgroup_bandwidth`, `FootprintStats` and the `BandwidthCheck`
fields keep their names, with `violating_windows` additive, so
`cross/differential.py` works untouched. Two answers do get stricter
on purpose: `checkable` needs no reasons rather than any window at
all, and present worker statuses must name who worked. A number with
more than 18 digits also refuses now, leading zeros included, which
is tighter than the value ranges alone and stated in the help.
Default stdout is still one JSON document, and CPU migration stays explicitly not a
violation. The guest, the load generator, the validation graph and
any cross README stay out of this slice, which is why the help carries
the defaults, bounds, exit codes and examples itself.

## Evidence

The file runs 136 cases. Of the first 110, 86 failed against the old
code and the two FIFO cases weren't run there because the old checker
hangs on them, which the probe had already shown; of the 26 a cold
review added, 25 failed against the reviewed tip and the other is a
guard for a pid just past the maximum. New cases are fixture JSONL
only, with no wall-clock budget and no live cgroup, although the two
guest smokes that were already in the file still fork their workers.
Signal cases wait on a marker written just before the blocked write,
so a hot machine changes which equivalent moment a signal lands in
and not the outcome. The selected 46-step plan is the farm's, held
until a delta review says READY at the tip. Local main moved past the
base after the first commit without touching these four paths, but two
of its paths are the validation components and graph, so whoever
restacks this should re-list the steps rather than reuse the 46.

## Resolution

[galaxy-preview] The slice landed in
`3deb0d964b0fdefeb286608d015d00c87d1c9c62`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `cross.dagrun.cpu-footprint` passed its
136 cases, and the landing risk this issue names plainly didn't arrive:
`cross.dagrun.differential` passed with `dagrun/boxed-cpu-bandwidth` itself
passing by name, so fail-closed bandwidth reasons and per-series checkability
held on a live boxed run rather than only on fixture JSONL. The differential's
two delegated-live-scope skips were the pin-run cases the live-scope node
measured, not this case.

The diagnostic gap stays a limit rather than becoming proof. A future red in
that boxed case still won't arrive with the guest log in hand, since the
differential runs in a temporary directory and its details omit
`bandwidth.reasons` and `stats.issues`; a rerun that keeps the logs is what
would explain one. No live proof for this slice is still owed beyond that.
