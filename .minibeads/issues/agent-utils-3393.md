---
title: 'resource-sampler-cli: --json answers a refusal too, and the record is always JSON'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T14:53:13+00:00
updated_at: 2026-12-23T15:21:12+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
puts `scripts/resource_sampler.py` with validation, among the commands
agents experience rather than install, and the shared contract says
`--json` prints its record on stdout and nothing else, errors included.
This sampler looked conformant already, because a sample has always been
one versioned JSONL line with its denominators and limits inside it. That
record is what a timer appends and later sizing reads, so it shouldn't
move, but `--json` itself didn't parse and a refusal beside it was prose
alone, when it wasn't a traceback.

Probing it found the sharper things, and they're all the same shape: the
header's promise wasn't true at its edges. Only a malformed command line
was supposed to refuse, with exit 2, yet `--interval-seconds nan` wasn't
`<= 0` and neither was infinity, so both reached the record as JSON no
strict caller can read. NaN then made every deadline comparison false
and the sampler spun through its samples at once, while infinity and
`1e308` raised in the sleep after the first sample had already landed.
An empty `--output=` dropped the write somebody asked for and sampled to
stdout at exit 0, and `--meminfo=` became the current directory, which
landed as a missing source in a sample that claimed to have run. A home
that doesn't exist traced back for a source or an output, because
`expanduser` raises `RuntimeError` and nothing caught it, while the
kernel paths weren't expanded at all. Nothing checked a write: a
directory or a parent that's a file raised at the open, a full stdout
raised after sampling, `--output /dev/full` died in the close, and the
help exited 0 for text nobody got. A name that isn't UTF-8 put a lone
surrogate in the record, a mount point with a raw byte could never equal
the path the caller named because mountinfo was read with replacement and
its octal escapes became Latin-1 characters, and a corrupt kernel file
chose how long its reason was.

A cold review cleared the writes and the mountinfo matching, then found
four promises the first cut hadn't finished. The parser trusted its
namespace during the parse, and argparse only refuses unknown words at
the end while a bad value goes where it stands, so whether `--jso`
earned a document on a refused line depended on where the bad word sat.
Bounding one corrupt reason didn't bound a file either: a `cpu.stat`
repeating a bad line 7,693 times named 7,693 holes, a 100,000-character
`subvol=` or device carried into the record whole, and 4,000-digit or
negative counters weren't judged as the unsigned kernel values they are.
A long output path still sized its refusal, since only the parser's
refusal got the bound, and a raw byte beside the literal characters
naming it showed as one label or one cgroup path, so a caller keying by
either would lose a record. Probing the fixes found one more of the same
shape, a regex nested past the recursion limit tracebacking at exit 1,
and it refuses with the other bad lines now.

A fresh survey picked this as the next slice rather than the residue
list. Across 631 local branches with a commit since Dec 18, the sampler
and its tests have no overlapping branch at all, and no caller in the
repository or the harness spells its flags: the slice 0 report names it,
and that's the whole list. Agent-usage still drags a version copy into 23
branches' manifest and lock, the planner and wrkviz overlap other work,
and gate and validate (78), local-ci-hub, wrkslots (174), vibe-talk,
farmd (205) and agentctl (115) are all crowded. `sweep_test_mounts.py`
and `private_tmp.py` are just as disjoint, but both delete things, and
their dry-run shape deserves its own round rather than riding along here.
Repository infrastructure as a component is busy, because it owns most
of `scripts/`, but this slice moves two files in it beside the shared
root changelog.

The number is surveyed rather than inherited. Across 2,122 refs, issue
files that have ever existed in reachable history run through 3392, no
commit message cites 3393, and none of the 575 worktrees carries a 3393
file. That survey is local, so publication wants the same recheck.

# Design

- The sample record doesn't move: same `schema: 1`, same kind, same
  fields and exits, because it's already the versioned document the
  contract asks for and a timer already appends it. `--json` adds only
  the unhappy path, one `resource-sampler-error/v1` document on stdout
  carrying the same words stderr got, usage errors included. Only the
  exact flag before `--` earns a document for a line the parser itself
  refuses, so `--output=--json` stays an inline path and `--json=1`
  stays a usage error; a line the parser parsed keeps the flag it parsed,
  abbreviation included, even when a later check is the one that refuses,
  which takes a state bit the parser only sets once `parse_args`
  returns, because its namespace mid-parse would let an abbreviation
  earn a document on a refused line depending on the bad word's place.
- An interval must be a positive finite cadence, and a finite one is
  slept in bounded pieces, since `1e308` seconds isn't a sleep Python
  will take in one go. Bounds and `--samples` keep their old refusals.
  A path somebody named must not be empty, with every empty flag named
  in one answer before any work runs, while a whitespace path stays a
  path. Every path expands the same way now, the kernel interfaces
  included, and a home that doesn't exist refuses by flag before any
  sampling, the output's included.
- Output that can't be written exits 2, whatever the sample would have
  said. The open, each line, the fsync an output file earns and the close
  are all checked, and the help and the error document go out through the
  same descriptor writer the neighbouring slices settled, so a closed
  stdout is a refusal rather than a help sent to stderr at exit 0. An
  output file that fills mid-stream ends the run with the refusal on
  stdout; when the sample's own stream is the one that failed there's
  nowhere a document could go, so the reason goes to stderr alone.
  Stderr stays best effort and can't move an exit the product already
  earned.
- Names that aren't UTF-8 are shown byte-escaped wherever the record or
  a refusal carries them, with matching on the raw spelling. Literal
  text that already spells one of the helper's escapes gets its
  backslash escaped in turn, so two names never publish as one, while an
  ordinary backslash isn't touched and valid subvolume names don't move.
  Showing isn't idempotent, so a string is shown once at the edge that
  publishes it: a quoted bad word and an output error keep their raw
  bytes raw on the way there, rather than letting `repr` or the
  filename inside an `OSError` escape them first. Mountinfo is read with
  surrogateescape and its octal escapes are decoded as bytes, so a mount
  point with a raw byte equals the path the caller named again and a
  UTF-8 subvolume comes back as itself; an escape past a byte, which no
  kernel writes, stays the literal text it was.
- Neither a corrupt file nor a refused word sizes what carries it. One
  hole per wanted key covers a file however often it repeats itself,
  with a key seen valid and corrupt keeping its value beside the hole,
  and every kernel integer is judged as an unsigned 64-bit value, qgroup
  and subvolume ids and meminfo's bytes included, while leading zeros
  past Python's digit limit don't turn a zero into a hole. A mountinfo
  device or subvolume over 4096 characters is a named hole rather than a
  shortened name, once per qgroup it leaves unnamed, because a shortened
  subvolume can classify under the wrong lane kind and the bytes beside
  the hole should still land. The refusal bound sits before the document
  and stderr split, after the showing, so an output path at the open, the
  write, the fsync or the close keeps one length on both streams. Real
  cardinality under caller-set bounds isn't capped, and a long path the
  caller named inside a record stays the identity it is.

What's left stays left. A baseline of missing sources still isn't a
failure, because that's the sampler's whole design: a sample with named
holes is the honest answer, and this slice doesn't invent an exit for it.
An interrupt still exits 0, `--samples 0` still runs until stopped, and
a FIFO named as the output still blocks at the open, the way it would
for any writer. There's no `-C`, no discovery and no `adv`: the sources
are the caller's to name, on purpose, and one command over them doesn't
hide a daily one.

# Acceptance Criteria

The tests drive the script as a subprocess over planted sources and read
every document back as a strict caller would, since Python's loader
accepts `NaN` and hands a lone surrogate back as a character. They pin
the record unchanged under `--json` beside usage and later-check refusals
with stderr asserted, the abbreviation, the spellings that don't earn a
document and an inline path that spells the flag, every empty flag in one
answer, NaN and both infinities beside a huge finite cadence that's slept
in pieces, a missing home behind each path, and output failures at the
open, mid-stream under a file-size limit, on `/dev/full`, on a broken pipe
and on a closed stdout, with stderr full beside them. A raw label and
cgroup path stay strict, a raw mount point matches and its UTF-8
subvolume comes back as itself, and a corrupt file a hundred thousand
bytes long doesn't stretch the record. All ten new cases failed on the
original code first. The review round pins the abbreviation on refused
lines in both orders beside every later check that still earns it, a
repeating `cpu.stat`, meminfo and `memory.events` with valid-and-corrupt
keys in either order, 4,000-digit and negative integers in every file at
the ends of the range, mountinfo fields over, at and past the bound with
repeated rows and ids nobody sampled, a long output path at the open, the
write, the fsync and the close, and shown-name chains beside the cache
label and cgroup path collisions themselves; its six cases failed on the
reviewed code first, the file passes 27 locally on the gate's Python 3.12
with strict mypy and the light checkers clean, and the reviewer's own
probes are clean against the fix.

No tool version moves, because repository infrastructure doesn't carry
one. A delta review comes before any farm run, the farm owes the selected
validation, which is where the neighbouring infrastructure tests and the
whole-tree types step run, and a gate in landing position comes after
that. This slice doesn't claim either, and it doesn't claim a live host:
no real qgroup, cgroup or cache was sampled anywhere in it.
