---
title: 'model-smoke-cli: --json names the rows, and a bad line spends nothing'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T15:37:06+00:00
updated_at: 2026-12-24T02:50:13+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
asks for an honest line about cost wherever a verb spends model tokens,
and `scripts/model_smoke.py` is exactly that verb: catalogue presence
isn't servability, so it buys one tiny turn per model for the rescue
plan in #3100 agentctl-rescue-agent. Its bare array of rows is the shape
that plan reads, so it shouldn't move, but `--json` itself didn't parse
and a refusal beside the rows was prose alone, when it wasn't a
traceback.

Probing it with fake binaries found the sharper things, and they're all
the same shape: the script spent first and judged later, if it judged
at all. A model named twice bought the same turn twice, whether the
caller typed it or the catalogue listed it, an empty model went to the
binary as an empty `--model`, and an empty catalogue answered `[]` at
exit 1, which is the code for no model working rather than no model
asked. A NaN, infinite or `1e308` timeout traced back, zero and
negative ones timed every model out at once and counted the exception's
own words as the answer's, and a missing binary traced back the moment
it had to list models. Text-mode capture did the same on a byte that
isn't UTF-8, after the turn had already been spent, while a failed
model's stderr — usually the only place the reason lives — was captured
and thrown away, so the row carried an empty detail. A huge answer sat
in memory whole to have its words counted, a grandchild holding a pipe
could hold the probe past its timeout, and nothing checked a write, so
the help exited 0 for text nobody got.

A fresh survey picked this as the next slice rather than the residue
list. Across 632 local branches with a commit since Dec 18, the script
and its tests have no overlapping branch at all, and no caller in the
repository spells its flags: its own test and the rescue plan are the
whole list. Agent-usage still drags a version copy into 23 branches'
manifest and lock, build-stamp is just as disjoint but fourteen
components depend on it, so its selection wouldn't be a slice, and gate
and validate (78), local-ci-hub, wrkslots (174), vibe-talk, farmd (205)
and agentctl (115) are all crowded. `private_tmp.py` and
`sweep_test_mounts.py` are disjoint too, but both delete things, so
their dry-run shape still gets its own round; the log archive fetcher is
larger and privacy-sensitive enough to want one as well. Repository
infrastructure as a component is busy, because it owns most of
`scripts/`, but this slice moves three files in it beside the shared
root changelog.

## What changes

- The bare array doesn't move: same keys, same order, same indent, and
  the same exits for a working model (0) and none working (1). `--json`
  names the answer `model-smoke/v1` with `ok` beside the rows, and a
  refusal answers one `model-smoke-error/v1` document carrying the same
  words stderr got, usage errors included. Only the exact flag before
  `--` earns a document for a line the parser refused, so
  `--binary=--json` stays a binary and a model named `--json` stays a
  model, while a finished parse keeps an abbreviated `--jso` for the
  checks after it.
- The line and the catalogue are judged whole before anything spends.
  A timeout must be positive and finite, `--binary` and a model name
  must not be empty, a model named twice refuses wherever it was named,
  and the catalogue refuses when it's empty, past 1000 models or
  1048576 bytes, or carrying a NUL or a name past 131071 bytes, which
  no command line can carry, and a command line that together with the
  environment comes too close to the host's total exec limit refuses
  as well. That counting follows the filename the spawn would resolve
  on PATH rather than the four bytes in argv, since the kernel copies
  the resolved filename twice where the binary is a script, and the
  child gets the environment that was counted, so duplicate keys and
  entries with no "=" can't ride along uncounted. A
  listing that fails says what the child said instead of "cannot list
  models", while one that overflowed says so promptly even where a
  grandchild still holds a pipe.
- Child output is read as bytes and drained whole. Words and the `42`
  word are judged as the text passes, so the counts stay exact however
  much a model says, while only the opening of each stream is kept and
  a token with no whitespace in it can't grow that state either. A
  failed row carries stderr's opening where the child gave one, a
  timeout keeps the partial words without inventing any, and the
  timeout ends the child's whole process group, including a grandchild
  still holding a pipe after the child answered. One deadline loop
  governs every wait, so a capped join can't shorten a long timeout,
  and the words that arrived are counted whole, a final unterminated
  one included, even where an escapee still holds a pipe.
- Names and answers that aren't UTF-8 stay strict JSON, with a raw byte
  and the literal characters naming it publishing as two models.
  Output that can't be written exits 2 whatever the verdict was, the
  help and a signal's error document included, and stderr stays best
  effort. An interrupt ends the child's group and exits 130, and
  SIGTERM while a child may exist does the same at 143 rather than
  orphaning a turn: signals are recorded across the spawn, the drain
  setup, the deadline loop, the kill and the grace instead of raised,
  so one can't cut across the cleanup itself, and one cleanup ends the
  group whenever there's a child. Both say a turn may already have
  been spent, a signal the caller ignored stays ignored, and the old
  handlers go back between children. A binary that can't
  start refuses only where it has to list models; named models still
  get their rows.

## Evidence and what's owed

The tests drive the script over fake binaries only, and counting fakes
prove the refusals spent nothing. Two cold reviews said CHANGES, and
both earned it. The first found a catalogue name no command line can
carry still spending an earlier model's turn, an interrupt whose
document couldn't be written exiting 130 rather than 2, the
pipe-holder branch shortening a long timeout to one capped join, an
overflow beside a holder waiting thirty seconds and blaming the clock,
an escapee dropping a final unterminated word, and two tests that
didn't prove their sentence on a hot host. The second attacked the
judgements the first successor named, and neither held as written: a
script binary resolved on a long PATH entry slipped past the exec
allowance, which had counted command[0], the environment that was
counted wasn't the one that was inherited, a signal around the spawn
or just after the wait left a live child behind, and truncation could
still publish half an escape in a detail.

This successor fixes those in the same amended commit. The exec case
is a Linux boundary case rather than arithmetic agreeing with itself:
under a small stack limit the tuned spawn really does come back E2BIG
directly, and the product refuses before the live model can spend,
while a raw execve spells the duplicate and equals-less environment
that os.environ can't see. Signals are delivered at the named points
in the runner -- during the spawn, in the drain setup, at the door of
the kill on every call, in the grace, and beside a spawn that couldn't
start -- and the reviewer's own probes reran against the fix. The file
passes 18 on Python 3.12, with strict mypy and the light checkers clean.

Nothing here has seen a real binary, a real catalogue or a real model
turn, and it shouldn't in validation. This successor wants a delta
review before any farm runs; the farm is held until that exists and the
disk freeze lifts, and its selected run remains the proof for the
neighbouring infrastructure tests and the whole-tree types step, with a
gate in position after it. Whoever lands it also owes the combined
tree against wherever main stands then, since the base isn't current
main any more and the root changelog has moved on both sides.

The accepted residuals are worth naming rather than discovering. A
spawn within an allowance of the total exec limit refuses before
spending, and the words say "too close to" because a short script a
little past that line does start directly. The catalogue listing isn't
checked against the total limit, which is right, since it can only
refuse and nothing has spent yet where it runs. Explicit models still
have no count cap, a subnormal timeout may still spawn before it
kills, no committed case waits out the listing's thirty seconds, and
the exact-131071 case stands aside where a small stack limit beside a
large environment would make the counted spawn itself too close to
the limit.

The number was surveyed rather than inherited. Issue files in reachable
history run through 3393 across 2,124 refs, no commit message cites
3394, and none of the 576 worktrees carried a 3394 file. That survey is
local, so publication wants the same recheck.
