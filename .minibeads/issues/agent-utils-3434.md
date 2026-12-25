---
title: 'liveness-probes-cli: a fixture file no longer writes the verdict line'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- wrkslots
created_at: 2026-12-24T05:18:44+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The two liveness probes a coordinator copies into a
harness are the next light CLI slice, and the lead finding isn't cosmetic. The
fixture probe copied an unknown state into its verdict line, so a state file
holding `x reason=no-agentctl-record` came back as `x reason=no-agentctl-record
agent=w1 rc=2` — the one bound line `wrkslots remove --attest-agent-stopped`
accepts a coordinator's attestation over. A file that says nothing recognisable
shouldn't be able to write protocol tokens into the answer.

The rest of the fixture line was just as loose. An empty `WRKSLOTS_PROJECT_ROOT`
meant the current directory, so whatever `.agent-liveness` happened to sit there
could answer dead for a project nobody named, and dead is the status wrkslots
trusts on its own. A missing root and a state file that isn't text both traced
back at exit 1, a name with a slash walked out of the fixture directory and read
a file elsewhere, and a hundred kilobytes of state came back as a hundred
kilobytes of output. The agentctl probe was careful where this one wasn't, but
it skipped evidence it couldn't read as evidence. A process identity that wasn't
an identity, a pane that named nothing, and an archive or rename journal that
wasn't a directory all went quietly unused on the way to dead or to that same
bound no-record line. An empty pane was worse than unused, since searching the
process table for it finds any process carrying an empty `HERDR_PANE_ID`.

One more thing the probe's own docstring already promised and didn't keep: every
outcome prints exactly one line. The warning for a skipped foreign record went
to stderr, and wrkslots only accepts a bound alive answer when the whole output,
both streams, is that line. So the record the probe was taught to skip still
blocked the verdict it was skipped for. Moving that count onto the line has a
sharp edge of its own, though. The bound no-record line says the whole registry
was read, and a skipped foreign record could have carried the queried name in
its rename history, which is why the probe reads foreign records at all; the
stderr warning used to make that answer unbound by accident.

The enumeration hid evidence the same way. `Path.glob` swallows the permission
error, so an archive the probe couldn't list came back as an empty one -- the
bound no-record line for a registry that really held the agent -- and a rename
journal directory it couldn't list let a dead verdict rest on journals nobody
looked at. `Path.exists` calls a dangling record missing on every Python and an
unreadable entry missing on some, so which registry shapes failed closed
depended on the interpreter a harness happened to copy the probe into. Asking
`lstat` about `agent.json` doesn't settle that on its own, since `lstat`
protects only the final component and the entry isn't the final component: a
dangling entry itself, or one a migration moved after its directory was
listed, gives the same ENOENT an empty directory gives.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather than the
repository alone. The earlier surveys walked scripts, executables and test
harnesses, so they never priced the shipped examples that carry their own
command lines; this one does, and `test_agentctl_liveness_probe.py` already
carries the agentctl probe's cases, so no manifest line is needed. None of the
713 recent branches with a delta since Dec 18 touches either probe or that test
file, and the real selector prices the five paths at 79 steps, with every
wrkslots shard selected in the same plan. The load generator still has no test
home at 47 and the demo mock none at 44, the mock agent's only test home is the
e2e file #3432 wrkslots-e2e-cli just took, the lifecycle fuzz harness is on
eight recent branches and the CPU-footprint guest's test file on the
cpu-footprint lane, and the PID 1 init is protocol at 71.

The number came from the survey starting at 3432. It covered 2,232 refs and 679
worktrees, beside 24,853 agentctl files in every queue state, 12,486 scratch
notes and 22,676 lane directory names. The recheck at 12:16 AM ET on Dec 24
found #3433 clipped-stills claimed by another lane moments earlier, so I
rechecked #3434 instead — local origin/main still 8b20378e21ab, 24,858 agentctl
files, #3434 only as an old upstream pull-request number in a scratch survey —
and claimed 3434 in the wrkbox, mu-farmroute and mu-condor queues before
touching any code. The next survey wants #3435 or later, checked fresh. I didn't
queue anything to mu-shadow itself.

# Design

The argument stays a wire format, because wrkslots calls both probes as `PATH
AGENT`. There are no options and no `--json` beside a line the caller already
parses as protocol, and there is no `--help` that exits 0, since 0 already means
dead and wrkslots trusts it without reading the output. A line a probe can't
judge prints a usage that names the environment, the fixture or registry and all
three statuses, on stderr, and answers 2.

The fixture probe judges its state instead of echoing it. The file has to be a
regular one holding exactly `dead`, `alive` or `unverifiable` with nothing
around the word but whitespace, read to a bound, so a pipe can't block the probe
until wrkslots' timeout and a stray log can't become the output. Valid lines
don't move at all, padding included. Anything else is one bound unverifiable
line with a reason that says whether the root, the file or the state was the
trouble, and the contents stay in the file. AGENT takes wrkslots' general name
grammar rather than the narrower agent-name rule, because a project that doesn't
run agentctl may still have slots recorded under older names, and this probe is
the only thing that can ever prove one of those free.

The agentctl probe keeps every verdict a readable registry earned before, word
for word, and stops doing without evidence it can't read. An identity agentctl
never pinned is still absent or null, which is how the real records write it,
while a present one has to name a usable process, boot included; a pane has to
name a pane; a rename journal has to name both ends; and a `.renames`, `agents`
or `archive` that's present but isn't a directory, dangling link included, is
unverifiable rather than absent. Every directory is enumerated rather than
globbed, and the probe asks the kernel whether a record is there, so a
permission or link-loop error reaches the error line instead of reading as
empty whatever Python runs the copy. Neither ENOENT nor ENOTDIR about
`agent.json` is taken at its word, because neither says which component it
was about: the entry itself has to still be a directory to be empty, or
still be the thing that isn't a directory, before absence counts. A listed
entry that's dangling or gone is a record nobody read, fatal for the queried
name and for the archive and counted for a foreign active record, which is
also what keeps an agent that migrates between the two listings from falling
out of both. The cost is a transient unverifiable when an agent stops in the
middle of a probe, and a rerun settles that. Stray files and empty
directories in a readable registry still aren't records, and hidden or
linked records still are, so readable registries keep their answers. Only a
missing `agents/` means layout 1: the registry itself vanishing between its
check and its listing used to walk on to the archive and answer dead.

Skipped foreign records are counted as `skipped_active=` on the verdict's own
line. Alive and dead keep that count, because each rests on evidence the probe
did read -- a live process, or an archived record agentctl wrote after stopping
the agent (#295). A foreign directory the probe may not look into is skipped the
same way as a malformed one, since it isn't different in kind. No-record is
different. When anything was skipped the answer is
`reason=registry-not-read-whole`, because the bound line is a statement that
the whole registry was read and no record ever carried the name, and a
truncated record whose history had just found the name proves the probe can't
say that. A verdict or a usage nobody received isn't one in either probe, so a
line that can't be written and flushed answers 2 whatever the evidence said.

# Acceptance Criteria

- A fixture file can't put `reason=`, `agent=` or `rc=` into the verdict, however long, multiline or unreadable as text it is, and the valid lines are the old ones exactly.
- No spelling of a bad line, `--help` included, exits 0 or 1 in either probe, and a name can't leave the fixture directory.
- Malformed identities, panes, journals and registry directories are unverifiable, never dead and never the bound no-record line, while null identities and panes still read as absent. A directory the probe can't list, a dangling or looping entry, and a registry that vanishes mid-probe aren't empty or missing either, on any Python, and neither is a listed entry that stops resolving -- an agent migrating or stopping mid-probe costs a transient unverifiable or a skipped count, never the bound line and never an uncounted dead.
- Every outcome is one line on stdout with nothing on stderr, skipped foreign records counted on it, and an unwritable verdict or usage answers 2. The count rides on alive and dead, while a registry with anything skipped answers `registry-not-read-whole` instead of the bound no-record line.

# Notes

The cases run both probes as wrkslots does, through the entry point with both
streams kept, because both streams are the output the caller judges. Sixty-two
of the new cases failed on the old probes for behavioural reasons, and the
compatibility cases — valid fixture lines, an older agent name, null identities
— passed there too, which is what makes them compatibility cases rather than
wishes. Nothing here proves a real removal goes through on this tip, that a
copied probe in a live harness behaves once it's recopied, or that the
standalone scenario, which drives the fixture probe through a whole slot
lifecycle, still passes; the held farm's wrkslots shards and its packaging steps
carry those, and whoever lands this still owes that look in particular.

No tool version moves, because both probes live under
`py/wrkslots/examples/`, which the version checker already excludes, and no
shipped wrkslots code moved. The versioned wrkslots changelog isn't the missing
home either, since its headings are versions and this change doesn't earn one.
What a coordinator does need is to know this update is one of the times the
setup skill's recopy rule applies, so the root changelog line says to copy the
probe again. The bounds are mine: a 4 KiB state
file, and a process ID no larger than Linux ever allocates. I also left the
nested agentcloud terminal identity alone, since teaching the probe a new
evidence source is a different slice from judging the line it already has.

## Resolution

[galaxy-preview] The slice landed in
`eba730c023b30db591d8220b5fde1db7f7a14f73`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_agentctl_liveness_probe.py` passed
116 cases with eight permission cases skipped because root reads through the
mode bits, and `packages.standalone.wrkslots` passed, so the fixture probe did
drive a whole slot lifecycle in a clean standalone install.

What stays unverified is live proof, and it's still owed: a real removal with a
recopied liveness probe in a live harness. That's deliberate rather than
forgotten, since a coordinator has to copy the probe again before any of this
governs a real removal, and the root changelog line in the landed batch says
so. This issue closes because the change it's about is delivered and gated.
