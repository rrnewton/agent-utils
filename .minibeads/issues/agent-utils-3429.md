---
title: 'agentctl-adapter-cli: --help no longer runs both Cargo builds, and Cargo''s answer holds only what a spec asked for'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T04:13:36+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The agentctl adapter producer is the next
light CLI slice, and its lead finding is that the script never looked
at its arguments. In a probe I ran against a fake Cargo,
`rust_binary.py --help` and a bogus command line each ran both Cargo
builds, tried to export the validation artifact and exited 0,
because the entry point called `main()` without passing `sys.argv`
along and `main` took no arguments to judge. That's more than a
missing help text: this is the `python.agentctl.build-rust` DAG step,
whose release compile peaks near 3 GiB, so a typo or a question about
the script cost a full adapter build and an artifact signal.

Cargo's own answer wasn't judged either. The agentctl package
declares three binaries, and the plain build returned every one of
them although its spec asks for agentctl alone, so a cache publish
counted herdr-agent and herdr-subagents against its cap and its
free-space floor and learned inputs from their dep-info, while
nothing copied them into an entry. A restored bundle and a cache hit
both return only the spec's binaries, which made the built path the
odd one out. A malformed Cargo line, a missing executable, a missing
Cargo, a build that timed out and an export the disk refused all
reached the DAG step as tracebacks, and the same binary reported at
two paths silently took whichever came last. Bytes that aren't UTF-8
in either captured stream traced back before any judging could run,
since the capture decoded strictly, and a garbled diagnostic on
stderr was lost entirely.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather
than the repository alone. None of the 708 recent branches with a
delta since Dec 18 touches the producer or its test, and the real
selector prices these four paths at 66 steps, with the test owned by
the agentctl shards and the build step it runs selected in the same
plan. The lighter-looking candidates weren't honest slices. The load
generator prices at 47 but no selected step would run a new test
beside it, the wrkslots shadow helper is tool code whose version
bump touches files hundreds of recent branches carry, and the
artifact bundle has no command line at all and prices at 112.

The number came from the survey starting at 3428, which #3428
adapter-cache-cli already holds. It covered 2,226 refs and 673
worktrees, beside 24,635 agentctl files in every queue state, 12,233
scratch notes and 22,387 lane directory names. I rechecked at 11:09
PM ET on Dec 23 — local origin/main still 8b20378e21ab, 24,640
agentctl files, #3429 only where the #3428 claim and packet said the
next survey wants it or later — and claimed 3429 in the queues before
touching any code. The next survey wants #3430 or later, checked
fresh.

# Design

The script judges its whole command line before any build. No
arguments keeps the DAG step's behaviour and its text answer exactly:
the bundle when the export wasn't declined, the three executables in
build order and the cache summary last. `-h` and `--help` alone print
the usage with the exit codes and examples, `--json` runs the same
build and answers with one versioned document naming each build's
executables, and anything else — an unknown word, help beside
something else, a repeated flag, a bare `--` — refuses at exit 2
without running Cargo. `main()` still defaults to the empty command
line rather than `sys.argv`, so a test that calls it isn't judged on
pytest's own arguments, and the entry point passes the real ones.

Cargo's answer is judged whole, and only the binaries a spec asked
for come back. A line that isn't JSON or isn't an object fails by
name instead of tracing back or being skipped, a binary reported at
two different paths refuses rather than picking the last, and a path
that can't even be stat'ed reads as a missing executable. Filtering
to the spec aligns the built path with a bundle restore and a cache
hit, which never held the extra binaries. One consequence is worth
naming: a cold cache may now learn fewer extras than it would have
from the other binaries' dep-info, so its index and key can differ
from a cache that learned under the old code. An index that already
exists keeps its extras, since publishing unions them, and the
narrower index is the honest one for a spec that names one binary.

Failures are one line at exit 1, with Cargo's captured compiler
diagnostics still on stderr where a DAG step can show why a build
failed. The capture itself decodes UTF-8 leniently, with replacement
characters, so a garbled stdout reaches the judging and reads as a
line that isn't JSON while a garbled diagnostic stays readable on
stderr beside the failure line. A timeout shows the diagnostics it
captured, a missing Cargo and an export the disk refused name the
error, and `--json` answers with one error document for each of
them. A declined bundle export still exits 0 for a standalone run,
because that's the artifact bundle's own contract: a DAG step that
declares the artifact fails on the missing signal instead. An answer
that can't be written doesn't keep its exit.

Compatibility is the point for a step both agentctl shards depend
on, so the specs, Cargo commands, target directory, export order and
signals, cache fallback, text lines and library callers don't move.
The library functions still raise what they raised for a failed
build. The one behaviour a caller might notice is a refusal where a
typo used to build, a clean exit 1 where a traceback used to be, or
a publish that no longer counts binaries its spec never asked for.

# Acceptance Criteria

- `--help` and `-h` build nothing, and a bogus, repeated or mixed
  command line refuses at exit 2 before Cargo runs, through the
  script's own entry point as well as `main`.
- No arguments keeps the DAG step's text lines in order, bundle
  first when there is one and cache summary last, while `--json`
  names both builds, a declined bundle as null, and refusals in one
  versioned document.
- Only the binaries a spec asked for come back, a repeated artifact
  at one path is one executable, and two paths for one binary, a
  malformed or non-object Cargo line and an executable that can't be
  stat'ed each fail cleanly.
- A missing Cargo, a timeout with its diagnostics and an export the
  disk refused exit 1 without a traceback, and output that can't be
  written doesn't keep its exit. Bytes that aren't UTF-8 do the same
  in text mode and under `--json`: a garbled stdout is the "isn't
  JSON" line with one error document where one was asked for, and a
  garbled diagnostic at a failing exit stays on stderr.

# Notes

The tests drive the script itself where the entry point matters and
use a fake Cargo everywhere else, with the cache disabled and the
export declined or stubbed. The non-UTF-8 cases put a real fake Cargo
script on `PATH` through the entry point, with the adapter cache off
so neither a bundle nor a cache entry can answer first, because a
mocked `subprocess.run` replaces the decode along with the process
and can't see a strict one. Nothing here proves a real release
compile, a real bundle signal or a host cache publish. Whoever lands
this still owes a look at `python.agentctl.build-rust` in the held
farm in particular, since that's the step that runs the real build,
and a filtering mistake would show up there as a missing executable
rather than in the fake's answer.

The other two producers still ignore their arguments. The wrkslots
and wrkviz scripts have the same entry-point shape, and neither
belongs in this slice: the wrkviz pair is carried by 23 recent
branches, and folding all three into one change would stop it being
disjoint. They're the obvious follow-ups once their files are free.

## Resolution

[galaxy-preview] The slice landed in
`b48a71ffed70aea64a9d15dd65853848227af4ce`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_rust_binary.py` passed 30 cases
across the agentctl shards, which passed whole, and
`python.agentctl.build-rust` passed with its artifact ready for the shards that
compare against it.

What stays unverified is live proof, and it's still owed in the narrow sense
the Notes mean: the build-rust step finished in about a second on a warm target
with the adapter cache unused, so a cold real release compile, a real bundle
signal and a host cache publish still haven't been shown. The follow-up the
Notes name also moved only part of the way: #3430 wrkslots-adapter-cli landed
in the same batch, while the wrkviz producer still ignores its arguments and
stays a follow-up once its file is free. This issue closes because the agentctl
producer it's about is delivered and gated.
