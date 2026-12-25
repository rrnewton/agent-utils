---
title: 'fake-herdr-cli: the differential fake no longer runs a command in a pane that is gone'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T05:40:11+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description


[galaxy-preview mu-shadow] The fake Herdr behind the end-to-end differential is
the next light CLI slice, and its lead defect isn't cosmetic either. `pane run`
never checked that the pane was there, so a command sent to `w9:p9` in a session
that had never held it really ran and wrote its marker, and the call exited 0.
An edition that lost its pane therefore still got its work done, and the
differential that exists to catch exactly that stayed green.

The rest of the session was just as willing. A pane that wasn't there could be
read, a tab that wasn't there could be renamed or closed, and a tab created in a
workspace that wasn't there became an orphan with a live stand-in shell.
`_option` took the first spelling it found and ignored everything else on the
line, so `workspace create` with no arguments at all made a workspace with a
null label, a third positional to `pane run` was dropped where the client might
have meant it as part of the command, and `pane get` with no pane traced back.
The files around the call weren't judged any harder: a typo'd `buzy` in
behaviour.json left a case thinking it had made every pane busy, `busy: "yes"`
and `busy: 1` read as idle, a corrupt state.json traced back, and an empty
signal mask from the launcher was recorded as no ignored signals at all, which
puts a measurement nobody made into the comparison the launcher's retries exist
to protect.

## Why this slice, and the number

A fresh survey picked it, and main had moved three vibe-talk commits since the
survey the parent handed over, so I re-ran the whole thing on 0471d1eadf9d
before choosing. None of the 713 recent branches with a delta since Dec 18
touches the fake or `test_herdr_differential_signals.py`, which already carries
the harness's own signal cases, so no manifest line is needed. The real selector
prices the four paths at 59 steps, and `cross.herdr-run.differential` is in that
plan, which matters because it's the evidence that can still change this. I
priced the neighbours rather than inheriting them: the source fingerprint and
the engine resolver both come to 414 steps because every Rust launcher depends
on them, provisioning to 290 and the vibe-talk emoji script to 282, the PID 1
init is protocol at 71, the mock agent's only real test home is the e2e file
#3432 wrkslots-e2e-cli took, and the load generator and demo mock still have no
test home at 47 and 44.

The number came from the survey starting at 3434. It covered 2,234 refs and 681
worktrees, beside 24,883 agentctl files in every queue state, 12,539 scratch
notes and 22,724 lane directory names. I rechecked #3435 at 12:37 AM ET on Dec
24, when local origin/main still named 0471d1eadf9d and 24,887 agentctl files
held #3435 only where the #3434 liveness-probes-cli claim, packet and report
said the next survey wants it or later. I didn't claim the number myself,
because the coordinator routes claims and dispatch for this slice, and the
coordinator claimed #3435 in the queues before sending the review or the
farm. A full
scratch walk still wasn't practical, and the scope is where assignments live.

# Design

The fake judges the whole line before it acts, against the lines both production
clients send in `py/herdr_run/client.py` and the Rust client beside it. Option
order and `--name=value` stay free, since a real command line takes both and the
differential already compares the argv itself; a command with no options takes
its positionals verbatim, so a label or a shell line that starts with dashes
still arrives as itself. A line it can't judge exits 2 with a usage, writes
nothing to stdout and leaves the state file exactly as it found it, while the
call is still recorded in calls.jsonl, because the call is evidence whatever the
fake makes of it. There's no `--help` and no `--json` of its own here: this
program's only reader is a client that thinks it's talking to Herdr, so the
replies keep Herdr's own shapes, word for word where they already existed.
Herdr's own `--json` on `status` is required, though, because both clients
always send it and a real server without it doesn't owe anyone that
document. The argv comparison catches one edition dropping the flag, but it
can't catch both editions losing it in a shared change, which is exactly
what answering bare `status` would have hidden.

`fail` and `raw` still win over the session, because a server that's failing or
lying doesn't judge whether a pane exists, and the hostile text and bytes that
aren't UTF-8 come back exactly as a case wrote them. They don't win over the
line itself. Without them the session answers as a session. A missing workspace,
tab or pane exits 1 in the words `pane get` already used, which is also what the
in-memory fake in `py/tests/herdr_fake.py` said all along, and `pane list
--workspace` for a workspace that isn't there stays an empty listing, as it is
there too. Duplicate workspace labels stay allowed, since the ambiguous-label
case depends on that being a session a server could really hold, and an ID is
never reused where a record still carries it, because the harness keeps a closed
pane's shell under its ID.

The behaviour file, the state this fake wrote and what the launcher handed it
get the same treatment. Unknown or typo'd behaviour keys, commands that aren't
commands, a command both failed and answered, mistyped values, duplicate JSON
keys and NaN all refuse the call at exit 2 instead of quietly meaning something
else, and a document nested too deep for the parser refuses in the same
words rather than tracing back. State has to be state this fake could have
written, relationships included: every tab holds the one pane it was created
with, a live pane's shell agrees with the kept record and appears in
`processes` with its own start ticks, a closed record still names a
workspace here and a recorded process, and IDs keep the one form the fake
mints them in. Counters may still fall behind the session, since the fresh-ID
defence exists for exactly that case. Absent launcher evidence still means a
direct run, while one variable without the other, or either present but
unreadable, refuses, since the launcher exports both variables on every call
and filling a missing half with an empty measurement is the bogus comparison
its retries exist to avoid.

Only a call that changes the session writes it back. The save channel -- the
temporary file beside state.json, never a symlink's destination -- is
established after the session judges the call and before anything starts or
stops, because discovering a full disk only after `pane run` ran its command
leaked a process nothing recorded, and a close killed a shell the state
still listed. A read-only, refused, failing or lying call doesn't conjure or
rewrite a state file at all, which also stops a lying `workspace create`
from leaving a session where none existed. The lock, the call log and that
channel each have to be a regular file, opened without following a symlink
and without blocking, with the descriptor itself judged. Refusing symlinks
alone wasn't enough, as the cold delta review showed: a FIFO at the channel
or the log hung the call forever, a read-only `status` included, and with a
reader attached a mutating call succeeded and renamed the FIFO itself over
state.json, while a FIFO at the lock was quietly accepted because that open
doesn't block. A look at the path comes first only so the refusal doesn't
depend on whether somebody happens to be reading; a path swapped after it is
still caught by judging what was opened. That isn't transactionality: a
write can still fail part-way through, in which case the processes that call
started are ended as groups while their leaders are still themselves, and a
shell a close already killed can't be unkilled.

# Acceptance Criteria

- A command sent to a pane that isn't there doesn't run, and a missing workspace, tab or pane can't be listed, created in, renamed, closed, read or run in.
- No dropped, extra, duplicated or unknown argument is answered around, and a refusal leaves the state file byte for byte as it was while still recording the call.
- The exact lines both clients send keep their replies, the misbehaviour cases keep theirs, and option order, `--name=value`, dashed labels and duplicate workspace labels stay free.
- A typo'd behaviour, a document too deep to judge, state this fake couldn't have written and launcher evidence nobody measured -- one half included -- refuse at exit 2 rather than meaning something quieter.
- A mutating call that can't establish its save channel doesn't act, a call that doesn't change the session writes no state, and a write that fails part-way ends the processes that call started, children included.
- A FIFO at the lock, the call log or the save channel refuses promptly at exit 2, with or without a reader attached, and never becomes the state.

# Notes

The cases install the fake under a scratch account home and drive it through its
own entry point, as the harness does, with both streams kept and only the
processes the fake recorded ended afterwards, each while its start ticks still
match. The one exception fails only the state write itself in process, since a
disk filling between establishing the channel and writing isn't something an
entry-point case can arrange deterministically. Eighty-eight of the original
95 new cases failed against the old fake, and the
seven that passed there are the compatibility ones: the full client lifecycle,
the empty pane listing, the misbehaviour replies and the handed evidence a real
launcher sends. Nothing here ran the cross differential itself, so nothing
proves that both editions still send only lines this fake accepts, or that no
case was quietly relying on an orphan tab or a command in a closed pane. The
FIFO cases hang against the fake that only refused symlinks, and the
mid-write command now keeps a real child in its group that outlives every
wait in the case, since bash execs a lone sleep and that shape couldn't tell
a group signal from a single PID. The differential itself belongs to the
gate that lands this, as `cross.herdr-run.differential`, and a red there
would be a
finding about an edition or about this fake's idea of a session, either of which
wants reading rather than loosening on sight.

The cold review pushed on the calls it was asked about, and three of them
settled where they stood. No tool version moves, because `cross/` isn't tool
code and no shipped herdr-run code moved, though the fake is herdr-run's own
differential fixture. Both asymmetries stay: an unknown workspace lists no
panes while it refuses a tab listing, because that's what the in-memory fake
does, and a closed tab's ID can come back where a counter fell behind,
because nothing keeps a record under a tab ID the way the shell record is kept
under a pane's. The bounds are mine too, a 4 MiB document and a nine-digit
`--lines`, and a typo'd `busy` pane ID still stays quietly idle, because a
case arms behaviour before the pane exists.

Two windows stay outside this. A command whose leader already exited can't be
ended as a group on a number alone, so a mid-write failure there leaves
whatever the leader left behind, and a shell a close killed before the write
failed stays killed while the state still lists it. Neither is reachable
through the deterministic blocked-channel cases, and real transactionality
isn't worth what it would cost a differential fixture.

## Resolution

[galaxy-preview] The slice landed as the batch tip itself,
`c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_herdr_differential_signals.py`
passed 122 cases inside `python.herdr-run.test`, and the proof this issue left
to the landing gate arrived: `cross.herdr-run.differential` passed with 1875
paired checks agreeing, so both editions still send only lines this fake
accepts and no case was quietly relying on an orphan tab or a command in a
closed pane. `cross.check.mypy` passed beside it.

No live proof for this slice is still owed. The two windows the Notes put
outside it stay limits of a differential fixture, named there rather than
hidden here: a command whose leader already exited can't be ended as a group on
a number alone, and a shell a close killed before the write failed stays killed
while the state still lists it.
