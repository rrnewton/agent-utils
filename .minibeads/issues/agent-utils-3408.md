---
title: 'standalone-check-cli: a bad line installs nothing, and --json carries the verdict'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T20:29:53+00:00
updated_at: 2026-12-24T02:42:38+00:00
---

# Description

[galaxy-preview mu-shadow] #3405 check-cli-residue recorded this one
plainly rather than absorbing it: the standalone and package checks
still owed their exit codes, 75 included, and the standalone one's
contradictory `--list --subset --keep` line belonged with a change
already paying for the package groups. This slice is that change for
the standalone half. The package checkers themselves aren't in it,
because they overlap other work and this one shouldn't wait on them.

Probing the lines found the usual sharper half. `--list --subset
wrkslots --keep` listed and stayed quiet about the check somebody
thought they'd asked for, `--root` on its own ran every subset, the
namespace runner accepted `--list --keep --subset` beside its own
protocol, a second `--root` won in silence, and `--root=` became the
current directory, because that's what an empty path means to Python.
`--json` didn't parse, the help named no exit, and a closed stdout
sent the help to stderr at exit 0. The failure paths had the same
shape: a manifest that wasn't UTF-8 traced back over the inventory,
an empty installed command met an index error where its shebang
should be, bad bytes from a scenario command replaced its exit with
a codec error, the runner's own interpreter probe stood outside the
boundary that names failures, and a sandbox that wouldn't delete was
left behind in silence.

A fresh survey picked this over the neighbours. Across 661 local
branches with a delta since Dec 18 the script has no overlapping
branch at all, and pricing the candidates with the real selector put
this one at 58 steps where the interrupt survey and the dependency
checks run to 62 with dagrun's cross differentials behind them.
Build-stamp still has fourteen dependents, the headless drill belongs
to agentctl, the log archive is credential-adjacent, and the Python
and Rust package checkers carry 19 and 10 overlapping branches. Two
shared lines everyone touches ride along, the root changelog and the
scripts README, beside one registration line in the component
manifest; the test file is new rather than an addition to the
packaging tests, so this slice doesn't share a core file with the
package work. The number is surveyed rather than inherited: issue
files in reachable history run through 3407 across 2,172 refs, no
commit message cites 3408, and none of the 619 worktrees carried it.
That survey is local, so publication wants the same recheck.

A cold review then pushed one layer down, where a real process meets
an interrupt or a timeout, and it was right to hold the farm. Each
scenario child leads its own session, so a terminal interrupt reached
the parent alone and left the command, or the whole namespace runner,
running inside a sandbox being deleted; a runner that took the
interrupt itself came back as a failure; the refactor had dropped the
base's `finally`, so an unexpected exception leaked the sandbox;
runner diagnostics were escaped twice on their way to the document;
and a timeout's unbounded reap could wait for a detached descendant
holding the pipes, which makes 75 a poor promise. The design below is
the successor's, and the review's smaller findings are in it too.

# Design

- The text keeps its shape, because the gate starts this check and
  its step log is the contract: the list, the OK line, FAIL and
  NO_RESULT on stderr, and the kept-sandbox line all read as they
  did. `--json` prints one `standalone-check/v1` document instead,
  the subsets with what each one installs and withholds for
  `--list`, and for a check every result beside the subsets that
  didn't run because one before them stopped the line. The document
  is taken when the run ends rather than streamed, since there's one
  subset today and a caller wants the verdict whole; the help says
  so, which is the boundary worth pushing on if a second subset
  makes the wait real. A refusal answers one
  `standalone-check-error/v1` document carrying the same words
  stderr got, usage errors included. Only the exact flag before
  `--` earns that document for a line the parser refuses itself,
  while a line it finished keeps an abbreviated `--jso`.
- A line that contradicts itself does no work. The list takes nothing
  beside `--json`, `--root` belongs only to the runner, and the
  runner is the script's own protocol rather than a third public
  mode, so it keeps its exact caller line and takes nothing beside
  `--root` -- `--json` included, because its stdout is the parent's
  diagnostic capture and a document there would become part of a
  no-result message. A scalar named twice refuses instead of letting
  the last one win, while naming a subset twice still checks it
  once, in table order either way, because scripts that combine
  lists shouldn't break over a duplicate. The runner's root is
  judged before anything runs in it: empty, missing and anything
  that isn't a directory are a bad line at exit 2.
- Exit 0 means every named subset worked alone, or the list printed;
  exit 1 means a subset failed; exit 75 means only that a generous
  backstop ran out; exit 2 is a bad command line or output that
  can't be written, the help included. An interrupt is 130 unless a
  failure or a backstop had already earned the verdict, which
  cleanup then keeps while explaining the sandbox it left; an
  interrupt during cleanup with no verdict earned is still 130. A
  text check whose OK line can't land doesn't spend the next subset's
  installation on a caller who isn't there. Probes and condition
  waits answer 75 when their backstop runs out -- the namespace
  probe, the interpreter's site-packages probe, the removal wait and
  the runner around it -- while an installation or scenario command
  that times out is work that didn't finish, so it still fails.
- No ending leaves a child running. Whatever ends a wait on a sandbox
  command or the namespace runner -- a timeout, an interrupt, or
  anything else -- kills the child's process group and reaps the
  child inside a bound, closing the check's own pipe ends when a
  descendant in a session of its own is holding them, so the check
  never waits for a process it didn't start. An interrupt met during
  that reap becomes the ending rather than abandoning it. The other
  direction counts too: a runner that answered the interrupt with
  130, or whose namespace machinery died by SIGINT first, is an
  interrupt in the parent and not a failed subset. The installation
  and probe commands stay in the check's own session, where a terminal
  interrupt reaches them directly, and their library runner already
  kills and waits on the process itself.
- The failures the exits promise are the ones the code returns. The
  suite inventory fails by name where a manifest can't be read,
  since shrinking it quietly is how a foreign command becomes
  invisible; an installed command that's empty, isn't UTF-8 or isn't
  a regular file is a failed installation through an open that
  doesn't block; command output decodes with replacements, so bad
  bytes can't replace an exit; and one helper asks an interpreter
  for its site-packages, inside the runner's failure boundary as
  well as the sandbox's. The runner's diagnostics carry a marker
  saying the runner already showed them, since captured text can't
  hold a surrogate and the parent's own prefix is shown as it builds
  it, so a raw byte and the literal text naming one keep their two
  spellings in stderr and the document alike. Cleanup sits in a
  `finally` and stays best effort, because a scenario can leave a
  busy tree: an exception nobody named still removes the sandbox or
  names it under `--keep` and then keeps propagating, rather than
  becoming a tidy verdict. A sandbox that's already gone isn't an
  error, a symlink or a file standing in its place is unlinked as
  itself and never followed, and a sandbox that couldn't be removed
  is named in both shapes while the verdict doesn't move, since
  whether a subset worked alone and whether its sandbox would delete
  are different questions.

What's left stays recorded. The package checks still owe their exit
codes, and this slice doesn't judge the subset table itself -- a
project that isn't there, a wheel the build never produced and an
unknown command still meet the checks that were already downstream
of them. There's no `adv` and no `-C`, because two public lines
don't need a tier and the script finds its own tree from its path.

# Acceptance Criteria

Fake subsets drive the command line, with the ordinary form beside
every refusal, because a real subset builds wheels and runs a slot
lifecycle: contradictory lines at exit 2 with no scenario run and no
sandbox made, the list's text byte-identical beside its document,
strict JSON for a pass, a failure, a backstop and an interrupt with
what didn't run named, kept and unremovable sandboxes, a sandbox
that couldn't be made, closed stdout for the help, the list and a
check that stops, a word that isn't UTF-8 in both streams, a
manifest that isn't UTF-8, an empty and a FIFO command, bad bytes
from a failing command, and the runner's exact line refusing outside
a namespace while its verdicts keep 0, 75 and 1 inside one. Eleven of
the twelve cases failed on the original code first; the runner
protocol passed there, as a control should.

The successor adds seven cases, and the process ones use real
processes because fakes can't see them: a real SIGINT to the parent
alone while a command and then the runner are being waited on, each
with a child of its own in the group; a runner answering 130 and one
dying by SIGINT; runner diagnostics carrying a raw byte and its
literal spelling all the way into the document, beside a failure
that still needs showing; a timeout whose detached descendant holds
the pipes, for the command and the runner, answered while that
descendant is still alive; an unexpected exception cleaning up,
naming a kept sandbox, and naming a cleanup that failed; the
interpreter probe's backstop as no result beside work that still
fails; and cleanup endings for a vanished, linked and replaced
sandbox and for an interrupt during cleanup after each verdict.
Cases wait on conditions and signal only the processes they started
and proved by their own marker. Strict mypy covers the touched
Python and the light checkers are clean. No subset was installed
locally, so `packages.standalone.wrkslots` on the farm is the real
proof for the lifecycle and for the namespace itself. The selected
58-step plan is listed only, the farm is held until a cold delta
review says READY at the successor's exact tip and the disk freeze
lifts, and a gate in position is owed after it. No tool version moves, because repository
infrastructure doesn't carry one.
