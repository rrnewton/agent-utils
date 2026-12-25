---
title: 'scaling-workload-cli: negative work refuses instead of recording an instant pass'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- dagrun
created_at: 2026-12-24T04:45:47+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The dagrun scaling workload is the next
light CLI slice, and its lead finding is that the workload clamped
what it wouldn't run. Negative work split as no work at all while
the report went on naming the negative value, so a bad
`DAGRUN_SYNTH_WORK` in example 07 recorded an instant pass in a
sweep instead of refusing, and negative memory quietly became none
beside it. A benchmark that answers a shape it didn't run is worse
than one that fails, because the sweep can't tell the difference
from a genuinely fast width.

The rest of the line wasn't judged whole either. `--jobs 0` reached
a ValueError traceback, argparse accepted abbreviations like
`--kin`, repeated options taking the last one, and help beside an
extra word, and numbers arrived in any spelling Python's `int`
takes, `1_0` and `+1` and other scripts' digits included. There's
no bound on the width, so a mistyped `--jobs` built that many
worker arguments before the pool even refused, and memory the
workers couldn't have traced back too.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. #3430 wrkslots-adapter-cli set the
workload aside because no selected step would run a new test beside
it, and that's true of a new file; `py/tests/test_sweep.py` is
already inventoried under dagrun for the sweeps this workload
exists for, so no manifest line is needed. None of the 711 recent
branches with a delta since Dec 18 touches either file, and the
real selector prices the four paths at 64 steps, with both dagrun
shards and both example runners selected in the same plan. The
load generator still has no test home at 47, the source fingerprint
prices at 414, the Node package provisioner at 286, the PID 1 init
is protocol at 71, and the wrkslots shadow helper looks quiet on
its own while its version bump reaches hundreds of branches.

The number came from the survey starting at 3430, which #3430
wrkslots-adapter-cli already holds. It covered 2,228 refs and 675
worktrees, beside 24,697 agentctl files in every queue state,
12,334 scratch notes and 22,470 lane directory names. I rechecked
at 11:40 PM ET on Dec 23 — local origin/main still 8b20378e21ab,
24,721 agentctl files, #3431 only where the #3430 claim and packet
said the next survey wants it or later — and claimed 3431 in the
queues before touching any code. The next survey wants #3432 or
later, checked fresh.

# Design

The workload judges its whole command line, and then its shape,
before any worker starts. `--kind` and `--jobs` are required,
`--work` and `--memory-per-worker-mib` keep their defaults, each
option may stand once in either spelling, and numbers are plain
decimal digits with leading zeros fine. Nothing clamps: work and
memory may be none but not negative, and the width runs from 1 to
4096 worker processes, which sits well past any topology a sweep
detects while keeping a mistyped width from building an argument
list and a pool nobody asked the host for. The library `run`
refuses the same shapes, booleans included, because a caller
shouldn't reach the clamps the command line can't.

The text line doesn't move. It keeps `kind= requested_jobs=
active_workers= work= checksum= pid=` exactly, and the cases pin
the checksum for every kind, since a checksum that moved would mean
the shapes themselves changed under a command-line slice. `--json`
carries the same facts with the memory request beside them in one
`dagrun-scaling-workload/v1` document, and a refusal or a failure
answers with one error document when an exact `--json` stands as a
flag rather than as somebody's value.

Failures keep their meanings apart. A bad line is exit 2, memory
the workers couldn't have or a pool that wouldn't start is one line
at exit 1, and an interrupt is 130 wherever it arrived, even when
its document can't be written. Stdout is judged before the work
runs, because a benchmark shouldn't spend its whole run for a line
nobody can read, and an answer that still can't be written doesn't
keep its exit. There's no bound on work or memory beyond what the
host answers for, since a sweep's own timeout and memory cap own
those, and the workload still runs where fork doesn't exist.

# Acceptance Criteria

- Negative work and memory, a width of none or past 4096, and the
  same shapes through the library all refuse, and none of them
  runs a worker first.
- The text line and every kind's checksum are unchanged, `--json`
  names the same shape, and the defaults don't move.
- Abbreviations, repeats, help beside anything else, a bare `--`,
  missing options and values, and numbers in other spellings
  refuse at exit 2 without a traceback.
- Memory the workers can't have exits 1, an unwritable stdout
  refuses before the work, and a real interrupt with workers
  standing answers 130.

# Notes

The cases run the script itself at small widths, and beside them I
ran example 07 through the real Python engine: all three kinds
passed at widths 1 and 2 with cgroup failure allowed, and a
negative `DAGRUN_SYNTH_WORK` failed the first step by name and
aborted the sweep where it used to pass instantly. Nothing here
proves a real sweep's timing, a cgroup memory high-water mark, or
the Rust engine delivering the width. Example 07 in both example
runners is in the held farm's plan, and whoever lands this still
owes one look at those runners in particular.

Two calls want a reviewer's push. The 4096 bound is mine rather
than the engine's, and a sweep on a host wider than that would need
it raised on purpose. No tool version moves either, with the
No-Version-Bump trailer saying so for the checker, because the
workload is an example beside dagrun rather than packaged dagrun
code, which is the same call #3413 profile-chart-cli and #3414
dagrun-examples-cli made for their scripts.

## Resolution

[galaxy-preview] The slice landed in
`595aab7252b2475cb43b45aa6a33b9010c36dec9`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_sweep.py` passed 88 cases, and the
look the Notes owed the example runners came back green in both editions:
`examples.run.python` and `examples.run.rust` each validated 10 examples, so
example 07 under the Rust engine no longer rests on the Python run alone.

What stays unverified is narrower than the Notes feared, and it's still owed: a
real sweep's timing and a cgroup memory high-water mark. The 4096 bound is
still this slice's rather than the engine's, and a sweep on a wider host would
need it raised on purpose. This issue closes because the change it's about is
delivered and gated.
