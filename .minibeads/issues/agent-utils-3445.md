---
title: 'gate-python-buffering: a closed pipe makes the liveness probes exit 120, and the gate inherits PYTHONUNBUFFERED from its launching shell'
status: closed
priority: 1
issue_type: bug
labels:
- gate
- wrkslots
- validation
created_at: 2026-12-25T08:00:09+00:00
updated_at: 2026-12-25T08:20:00+00:00
closed_at: 2026-12-25T08:20:00+00:00
---

# Description

[galaxy-preview] Both example liveness probes promise that output nobody
received answers 2, the unverifiable status. They only keep that promise
when the ambient environment happens to set `PYTHONUNBUFFERED=1`. Without it,
a closed pipe makes each probe exit 120, which is CPython's status for a
failed flush during interpreter shutdown.

The gate has the matching half of the defect. `scripts/gate.py` never names
`PYTHONUNBUFFERED`, and `_child_environment()` starts from the launching
process's whole environment apart from the two priority variables. A gate's
result therefore depends on whether the shell that launched it exported
unbuffered Python, and nobody reading the gate reason or the ledger can see
which environment actually ran.

Fixing only the gate would hide the product bug rather than repair it. These
probes are standalone examples a harness copies and registers as its liveness
command, so they'll keep running in ordinary shells where nothing sets the
variable. The probes need to honour their own exit-status contract in any
environment, and the gate needs to own the value it passes to its children.

## What was seen

A full gate on 2026-12-25 passed 83 of 85 steps, and its only reds were three
cases in `py/wrkslots/tests/test_agentctl_liveness_probe.py`, split across
`python.wrkslots.shard-9` and `python.wrkslots.shard-11`:

- `test_a_verdict_nobody_received_is_unverifiable` got exit 120 with an
  `Exception ignored` broken-pipe message on stderr, where it wants
  `(2, '')`.
- `test_a_usage_nobody_received_is_unverifiable[probe0]` and `[probe1]` got
  `(120, '')` where they want `(2, '')`.

Each case spawns `py/wrkslots/examples/liveness_probe.py` or
`py/wrkslots/examples/agentctl_liveness_probe.py` with the stream under test
attached to a pipe whose read end is already closed. The failure is arranged
before the child starts, so load and timing have nothing to do with it. The
launch had deliberately removed `PYTHONUNBUFFERED` from a shell that normally
exports it, which is why earlier gates in the same chain never saw the red.

## The controls

The three cases ran solo on fresh archive extracts of two exact trees, the
base `c936e75b6bf3` and the gated tip `c9e063bd2e10`, once under the gate
environment with neither `PYTHONUNBUFFERED` nor `PYTHONPATH` set and once
with `PYTHONUNBUFFERED=1`:

| Tree | Gate environment | `PYTHONUNBUFFERED=1` |
|---|---|---|
| `c936e75b6bf3` | 3 failed, the same cases and error lines | 3 passed |
| `c9e063bd2e10` | 3 failed, identical to the base | 3 passed |

A direct replay fills in the part the verdict case can't show, because that
case stops at the first probe in its loop. Both probes, extracted from each
tree on its own, exit 120 with the variable unset — a dead verdict on a
closed stdout and a usage line on a closed stderr alike — and both exit 2
with nothing on either stream once it's set to `1`. The two probe blobs are
identical between the trees. Replaying the usage shape under all four
combinations of `PYTHONUNBUFFERED` and `PYTHONPATH` also showed the switch
is `PYTHONUNBUFFERED` alone, so the cleaner environment's other removal
didn't contribute.

## Why the explicit flush isn't enough

Both probes already catch the write failure. `verdict()` writes its line to
`sys.stdout`, flushes, and returns 2 on `OSError`, and the usage path does
the same on `sys.stderr`. The trouble is what a buffered text stream keeps: a
flush that fails leaves the unwritten bytes in the buffer, interpreter
shutdown tries to flush them again, fails again, prints `Exception ignored`
where stderr is still open, and exits 120 in place of the 2 the code
returned. Unbuffered output never holds those bytes, which is the whole
difference the environment variable makes.

The tree already solved this once. `py/herdr_run/output.py` documents the same
120 and writes encoded bytes straight to the descriptor with `os.write`,
retrying a short write, so shutdown has nothing left to retry whatever the
environment says. The probes can't import that module, because a harness
copies each one on its own, but they can carry the same small write loop.

The direction stays safe, at least. wrkslots reads 120 as unverifiable with
an "unexpected rc" detail, so a lost dead verdict was never going to
authorise a removal. What's broken is the contract the probes document, the
honesty of the detail a coordinator reads, and any gate launched from a
shell that doesn't export the variable.

# Design

- Each probe writes its verdict line and its usage text directly to the
  descriptor, looping over short writes and interrupted ones, and a write
  that fails still answers 2 unless the verdict itself arrived whole. No
  buffered text stream holds the bytes afterwards, so shutdown can't change
  the status. A direct write that isn't a full line doesn't count as a
  received verdict either.
- `scripts/gate.py` sets `PYTHONUNBUFFERED=1` itself in
  `_child_environment()`, beside the other values the gate already owns for
  its children, with a comment saying why. An inherited unset, empty, `0` or
  any other spelling all become the same value, for the preflight and for
  the admitted command alike, since both go through that function. A caller
  who wants different buffering can run the steps directly; a gate is a
  recorded run, and its children's Python shouldn't vary with the shell
  somebody happened to launch it from.
- The gate's Python neighbours get one audit pass in the same change.
  Variables such as `PYTHONPATH` either come under the gate's ownership or
  keep travelling with the reason written down, rather than the next red
  having to rediscover which ones the launching shell controlled. The
  controls above only clear `PYTHONPATH` for this red, and the issue
  shouldn't read as clearing it generally.
- The tests arrange the failure instead of waiting for it. A pipe whose read
  end closes before the child spawns is an event the test owns, and it works
  the same on a hot machine as on a quiet one, so no sleep, poll or
  wall-clock budget belongs in these cases. A subprocess timeout stays only
  as the harness guard against a child that never exits, never as part of
  what's asserted.

# Acceptance Criteria

- Both probes exit 2, with nothing on the other stream, for a dead verdict on
  a closed stdout and a usage line on a closed stderr, in every environment
  the tests name: `PYTHONUNBUFFERED` unset, `0` and `1` at least. The cases
  spawn the real probe files, because the defect lives in interpreter
  shutdown and an in-process call can't reproduce it.
- The new or widened cases fail on the old probes first, and the unset and
  `0` spellings don't depend on what the test runner inherited, since the
  test builds each child's environment itself.
- A verdict that arrives whole keeps its status and its exact one line, and a
  short write is finished or answered 2 rather than left as a partial line
  carrying a dead status.
- `_child_environment()` returns `PYTHONUNBUFFERED=1` whatever the launching
  environment held, and a test covers the inherited spellings beside the
  values the gate already forces for its children.
- The three `nobody_received` cases run in their shards and pass in a gate
  launched from a shell without `PYTHONUNBUFFERED`, which is the launch shape
  that found this. The solo controls above aren't gate credit and don't
  substitute for that run.

# Notes

Found while judging the gate for #3443 validate-request-cli and
#3444 quarantine-expiry-ignored. That slice touches nothing under
`py/wrkslots` and the controls reproduce the reds on its exact base, so this
issue is the environment defect rather than a finding against the slice, and
it wasn't folded into a tree that had already gated. Related:
#3434 liveness-probes-cli, which gave the probes the nobody-received contract
these cases judge, and the direct-descriptor writes in
`py/herdr_run/output.py`, which settled the same shutdown flush for herdr-run.

Delivered in the change that closes this. Each probe carries its own small
write loop, since a harness copies one file on its own: encoded bytes go
straight to the descriptor, a short or interrupted write sends the remainder
again, and a write that makes no progress is a failure rather than a spin.
Only the whole text counts as received, so a verdict cut off part-way answers
2 instead of keeping the status wrkslots trusts on its own. That last shape
wasn't in the controls above, and it's the worse one -- with the variable set,
the old probes landed ten bytes of a dead line under a file-size limit and
still exited 0.

`_child_environment()` owns the children's Python through the one door the
preflight and the admitted command share. Buffering becomes `1` in every
spelling, and the switches beside it that change what an interpreter computes,
prints or exits with don't travel at all, `PYTHONOPTIMIZE` included, since it
strips asserts out of the code under test. Where things live still travels:
`PYTHONPATH` isn't cleared generally, because a gated command can import from
it on purpose and a step that needs an exact path sets its own, and the
comment beside the list in `scripts/gate.py` gives the reason for each side.
The gate's own overrides land before the forced values, so one of them can't
reopen a door the shell just lost.

The new cases spawn the real probe files with the failure arranged before the
child exists, and they build each child's environment themselves across unset,
empty, `0` and `1`, because the original three cases pass in a shard once the
gate forces the variable whether or not a probe was repaired. Twenty of
them failed behaviourally on the old probes, beside two write-loop cases
that named a symbol the old files didn't have yet, and seven gate cases
failed on the old gate. What this tree hasn't proved for itself is the last acceptance line: the gate that
lands it has to launch without `PYTHONUNBUFFERED` in its shell, with the
original three cases named in their shards beside the widened ones, since a
green from an ambient shell wouldn't prove the gate half. Focused runs aren't
gate credit here either.
