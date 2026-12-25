---
title: 'wrkslots-adapter-cli: --help no longer runs the Cargo build, and Cargo''s whole answer is judged'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T04:28:39+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The wrkslots adapter producer is the next
light CLI slice, and its lead finding is that the script never looked
at its arguments. In a probe I ran against a fake Cargo,
`rust_binary.py --help` and a bogus command line each ran the Cargo
build, tried to export the validation artifact and exited 0, because
the entry point called `main()` without passing `sys.argv` along and
`main` took no arguments to judge. That's more than a missing help
text: this is the `python.wrkslots.build-rust` DAG step, whose cold
release compile measured 161 seconds and 1.43 GiB, so a typo or a
question about the script cost that build and attempted an artifact
signal beside it. The #3429 agentctl-adapter-cli issue names this
script and the wrkviz one as the follow-ups with the same shape, and
this is the one whose files are free.

Cargo's own answer wasn't judged whole either. The reader returned
at its first matching artifact, so a wrkslotsd reported again at
another path quietly took the first path, and a malformed line after
the binary was never even read. Before the binary the shapes split
the other way: a scalar line was silently skipped, while a blank
line and a line that wasn't JSON each traced back. A missing Cargo,
a build that timed out, an export the disk refused and a stamp
refusal from a tree that moved during the build all reached the DAG
step as tracebacks too. The capture decoded Cargo's streams
strictly besides, so one byte that isn't UTF-8 in a warning turned
a successful build into a codec line and erased the compiler
diagnostic on a failed one, and a line nested past the recursion
limit traced back inside the failure handler that was printing the
diagnostics. A restored bundle also came back by
position rather than by name, which is safe only while the bundle
keeps its promise to carry exactly the spec's binaries.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. None of the 709 recent branches with a
delta since Dec 18 touches the producer or the test file that
already carries its adapter cases, so no manifest line is needed,
and the real selector prices these four paths at 79 steps, with the
build step it runs and every wrkslots shard selected in the same
plan. The lighter-looking candidates weren't honest slices. The
load generator prices at 47 and the scaling workload at 51 but no
selected step would run a new test beside either, the emoji table
and the cargo runner price at 282 and 414, and the PID 1 init is
internal and already polished.

The number came from the survey starting at 3429, which #3429
agentctl-adapter-cli already holds. It covered 2,227 refs and 674
worktrees, beside 24,662 agentctl files in every queue state,
12,276 scratch notes and 22,422 lane directory names. I rechecked
at 11:24 PM ET on Dec 23 — local origin/main still 8b20378e21ab,
24,669 agentctl files, #3430 only where the #3429 claim and packet
said the next survey wants it or later — and claimed 3430 in the
queues before touching any code. The next survey wants #3431 or
later, checked fresh.

# Design

The script judges its whole command line before any build. No
arguments keeps the DAG step's behaviour and its text answer exactly:
the bundle when the export wasn't declined, the executable, and the
cache summary last. `-h` and `--help` alone print the usage with
the exit codes and examples, `--json` runs the same build and
answers with one versioned document, and anything else — an unknown
word, help beside something else, a repeated flag, a bare `--` —
refuses at exit 2 without running Cargo. `main()` still defaults to
the empty command line rather than `sys.argv`, so a test that calls
it isn't judged on pytest's own arguments, and the entry point
passes the real ones.

Cargo's answer is judged whole before anything is handed over. A
blank line is nothing, a line that isn't JSON or isn't an object
fails by name wherever it stands, and wrkslotsd at two different
paths refuses rather than picking the first, while the same artifact
repeated at one path stays one executable. A path that can't even
be stat'ed reads as a missing executable, because a mode-000 parent
raises on the stat itself. An arrival comes back by name, too: a
bundle or a build that somehow carries no wrkslotsd refuses instead
of handing the shards whichever executable came first.

Failures are one line at exit 1, with Cargo's captured compiler
diagnostics still on stderr where a DAG step can show why a build
failed. The capture itself decodes UTF-8 leniently, with
replacement characters, so a garbled warning can't fail a good
build, garbled stdout reaches the judging and reads as a line that
isn't JSON, and a garbled diagnostic stays readable on stderr
beside the failure line. A line nested past the recursion limit is
the named "isn't JSON" refusal in the judging, and the diagnostics
reader that runs inside the failure handlers skips it like any
other unreadable line, where no sibling handler could rescue it.
A timeout shows the diagnostics it captured, and a missing Cargo,
an export the disk refused and a malformed answer name the
error; `--json` answers with one error document for each of them.
The stamp refusal belongs in that set without losing its meaning,
since a tree that moved during the build has no honest revision and
quietly rebuilding over it would hide exactly the race the stamp
exists to catch. A declined bundle export still exits 0 for a
standalone run, because that's the artifact bundle's own contract:
a DAG step that declares the artifact fails on the missing signal
instead. An answer that can't be written doesn't keep its exit.

Compatibility is the point for a step every wrkslots shard depends
on, so the spec, the Cargo command, the target directory, the export
and its signal, the cache fallback, the stamp and its Git reads, the
text lines and the library callers don't move. The library function
still raises what it raised for a failed build, and the cases that
kept the stamp real still do. The one behaviour a caller might
notice is a refusal where a typo used to build, a clean exit 1 where
a traceback used to be, or a refusal where Cargo's answer held more
than the first wrkslotsd it mentioned.

# Acceptance Criteria

- `--help` and `-h` build nothing, and a bogus, repeated or mixed
  command line refuses at exit 2 before Cargo runs, through the
  script's own entry point as well as `main`.
- No arguments keeps the DAG step's text lines in order, bundle
  first when there is one and cache summary last, while `--json`
  names the executable, a declined bundle as null, and refusals in
  one versioned document.
- Cargo's whole answer is judged: a bad line after the binary still
  counts, a scalar and a malformed line fail by name, a blank line
  and a repeated artifact are fine, and two paths refuse.
- A missing Cargo, a timeout with its diagnostics, a stamp refusal
  and an export the disk refused exit 1 without a traceback, a
  stamp refusal doesn't rebuild, and output that can't be written
  doesn't keep its exit. Bytes that aren't UTF-8 don't lose the
  build in text mode or under `--json`: a garbled warning beside a
  valid artifact still succeeds in whichever answer was asked for,
  a garbled stdout is the "isn't JSON" line with one error document
  where one was asked for, and a garbled diagnostic at a failing
  exit stays on stderr. A deeply nested line between two
  diagnostics erases neither, on the timeout path too, and a
  library caller gets the named refusal.

# Notes

The tests drive the script itself where the entry point matters and
use a fake Cargo everywhere else, with the cache disabled and the
export declined or stubbed. The non-UTF-8 and deeply nested cases
put a real fake Cargo script on `PATH` through the entry point,
with the adapter cache off so neither a bundle nor a cache entry
can answer first and Git still behind the fake for the stamp's
reads, because a mocked `subprocess.run` replaces the decode along
with the process and can't see a strict one. The timeout's nested
line stays mocked, since the product timeout is 900 seconds.
Nothing here proves a real
release compile, a real bundle signal or a host cache publish. One
mocked case checks the provenance lands beside the fake's binary,
and the entry-point cases keep the stamp's Git reads real; the rest
say there's no HEAD to stamp with, which is a shape the cache
already handles, because the snapshot is the slow part of a fake
build. Whoever lands this still owes a look at
`python.wrkslots.build-rust` in the held farm in particular, since
that's the step that runs the real build and exports the artifact
every shard then depends on.

Two couplings are worth naming, because the paths don't overlap.
This slice follows the command-line shape #3429
agentctl-adapter-cli sets for the agentctl producer, which hasn't
landed. That slice's review changed the shape in exactly one
place, the lenient decode at the capture site, and this producer
carries the same change now; a later review that moves the shape
again wants the same change here. It also catches what the base
cache raises, while #3428 adapter-cache-cli makes the cache's own limits refuse by name and
teaches its summary to report an unusable cap instead of raising.
The combined tree settles that coupling in the cache's own terms
rather than this issue's first guess: a bad limit doesn't exit 1
through the producer, because the cache never fails a build, so on a
miss the build runs while the cache judges all four limits before any
prune or write, nothing is published or pruned, and the summary's
event names the variable. Only a bad byte cap makes the summary say
the cap is unusable, because that's the one limit the summary reads,
and a hit or a restored bundle doesn't judge the limits at all; the
cited case proves a bad free-space floor on the miss and then a bad
byte cap in the summary, as two steps rather than one
(`test_a_bad_limit_still_lets_the_build_run_and_prunes_nothing`).
#3415 build-stamped-cli landed between this slice's review and its
batch, and its stamp judge refuses a file nobody can execute. That
slice made the two older adapter fakes in this file executable; the
landing delta keeps both of those lines and gives this slice's own
fake-binary helper the same mode, since a fake Cargo reporting an
executable should produce one.

The wrkviz producer still ignores its arguments, and its file is
carried by 23 recent branches, so it stays a follow-up once it's
free.

## Resolution

[galaxy-preview] The slice landed in
`78059ea58dcacd8b74c049a30dbd9ff3d03a7488`, beside the landing delta in
`ea18de575fa77f4d9786d3bd292de97f0c00cdc6` that keeps the build-stamp slice's
executable fakes, gives this slice's own fake-binary helper the same mode, and
settles the bad-limit coupling in the cache's terms. The one admitted gate is
the landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_active_state_rust.py` passed 52
cases with one case skipped because the gate process could stat through a
mode-000 parent, every wrkslots shard passed, and `python.wrkslots.build-rust`
passed with its artifact ready.

What stays unverified is live proof, and it's still owed in the narrow sense
the Notes mean: the build-rust step finished in about a second on a warm target
with the adapter cache unused, so a cold real release compile, a real bundle
signal and a host cache publish still haven't been shown. The wrkviz producer
still ignores its arguments and stays a follow-up once its file is free. This
issue closes because the wrkslots producer it's about is delivered and gated.
