---
title: 'headless-drill-cli: the drill checks its evidence, and cleanup answers first'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- agentctl
- cli
created_at: 2026-12-24T00:39:44+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] This is the next disjoint light slice beside
#3413 profile-chart-cli, #3414 dagrun-examples-cli and #3415
build-stamped-cli. A fresh survey picked the headless Muse drill
rather than inheriting it. Across 692 local branches with a delta
since Dec 18 the script has no overlapping branch at all, and pricing
the candidates with the real selector put this slice at 67 steps once
its new test file is registered, the profile report at 62, the PID
namespace init at 70 and the log archive and `slot_root.py` at 45
each. Those cheaper names aren't better ones: `slot_root.py` is a
library, the namespace init is protocol whose stdout belongs to the
command it runs, the profile report's command line lives in shipped
dagrun code, and the log archive is a credential-adjacent 3,581-line
fetcher. The drill stayed passed over because it drives a live lane,
but a fake agentctl can answer in the producers' shapes, so the
judgements don't need a built binary, cargo or a model.

The lead finding isn't the command line. The drill could pass a lane
it hadn't proved. The echo receipt and the cancelled receipt went
unread past their exit codes, doctor's first row stood for this lane
when the registry was fresh, and nobody judged doctor at all after
the interrupt. A wrapper answer missing `busy` read as idle too,
which lets an echo finish before its turn began, and the idle
interrupt accepted any exit 75 whose text happened to contain the
words "no turn is running", a different refusal included. Malformed
JSON folded into a stdout/stderr dictionary and the checks then read
missing fields as false.

Cleanup had the same shape. The drill printed its evidence before it
stopped the lane, so a full stdout or a signal in the print could
leave the report and the wrapper disagreeing. A stop that timed out
raised over the failure that caused it, `--clean` ignored removal
errors and exited 0 over a root that still stood, and an existing
empty directory was adopted and then removed as though the drill had
created it. A root that was a file traced back, a missing binary
created the root before it refused, inherited Herdr pane and
workspace variables reached the lane, duplicated flags let the last
one win, and `--json` didn't parse.

The number was surveyed rather than inherited, twice, and the first
survey was the weaker one. It read the repository alone and picked 3417,
which was already assigned to the Documents channel filter in a lane that
hadn't committed yet, so the resurvey read the assigned and live lanes and
the scratch beside the repository. Across 2,212 refs and 659 worktrees,
with the agent queues, purposes and notes included, 3416, 3417 and 3418
belong to other lanes, a concurrent slice took 3419 while the survey ran,
and nothing claimed 3420 anywhere; the claim went into the coordinators'
queues before the renumber, since a number only my scratch knows about
isn't claimed at all. The renumber moves only this issue, the changelog
line and the commit body, so the drill and its tests didn't change by a
byte. That survey is local, so publication wants the same recheck.

# Design

- The evidence has to name this lane, and this is the boundary worth
  pushing on. A cold review of the first tip showed how far it has to
  go: `delivered` only means an input started, so the echo's turn
  has to end completed and the slow turn interrupted in the event
  log's own outcome, and the row around the wrapper is evidence too,
  since a stopped lane in another directory with work failed in its
  queue used to pass on an idle wrapper inside it. Every poll is
  judged whole -- identity, lifecycle, queue, session, a harness
  that hasn't exited, and a wrapper that's only starting, idle or
  busy -- beside the start's own status row, doctor at either exit
  with its findings named first and every other finding list empty,
  send arrays and recipients agreeing with their outcome, receipts
  naming their generation, and a stop whose archive sits under this
  registry with exactly one of asked and recorded true, which is
  what `--clean` rests on. A cancel that answers pending under the
  delivery lock gets a bounded wait for its receipt, in the shape the
  producer actually writes in transit: a pending or in-flight headless
  receipt is the queue reader's own document, with no pane, no deadline
  and the queue copy under this registry, while settled phases keep the
  slim one and a held note refuses, because this drill queues no
  delivery order and stands under no journal. The receipt takes no
  lock and reads the queue twice, so the same scan can land between
  those reads and leave the queue reader's cancelled document or no
  document at all; the poll rereads either under its deadline and
  names a persistent error when the deadline runs out, while an
  incoherent document still refuses on the spot. The idle
  interrupt is the producer's one exact line on stderr. The tail's
  text still isn't proof of the echo, because it contains the prompt
  as well as the answer, and counts like pids and turn numbers are
  typed rather than pinned. Typed means the JSON type is judged
  before the value, recursively for queue dictionaries and send
  arrays: a delta review showed Python's own equality mixing
  `paused: 0`, `ok: 1` and boolean queue counts into a green drill
  that cleaned its root, and a boolean isn't a count.
- Cleanup runs before the report, and it answers for itself. A start
  that registered the lane and then failed still gets a stop, a stop
  that times out or refuses keeps the root and joins the failure
  instead of replacing it, and an interrupt in the stop gets one more
  attempt, since a signal while the command waits can end the command
  rather than the wrapper. `--clean` removes only the directory whose
  device and inode this drill recorded at creation, then proves it
  went away. The outcome stands in the run before a byte is written,
  so a signal in the reporting, in setup or while the root stands
  half-made re-reports the same failure and cleanup state instead of
  finishing again, and SIGTERM cleans up as an interrupt does. The
  stop and the removal each carry the first signal's exit code
  rather than a boolean, since the one committed SIGTERM case landed
  during a send, which was the one place the code was remembered; a
  signal in the reporting doesn't rename an ending the first signal
  already settled either. A
  second signal inside that recovery, a crash and a kill can still
  leave a lane nobody stopped; the drill doesn't pretend a destructor
  would survive one.
- The root is fresh in the strong sense. It must not exist in any
  shape, a dangling link included, while its parent may be a symlink
  because `/tmp` often is. The root and the directories under it are
  private whatever the umask says. The binary has to be an executable
  regular file, the model a name, stdout open for writing and the
  control socket short enough to exist before anything is created.
  The line pins `--term-backend herdr` with both terminal binaries
  dead, because the client never reads HERDR_BIN and an inherited
  tmux routing opened the viewer, and the terminal, box and agentctl
  routing families don't reach the lane as a class, since the
  detached wrapper inherits the environment rather than the flags.
  The drill also turns the tab-only timer off itself, because dropping
  the `AGENTCTL_` family dropped validation's off-switch with it and a
  throwaway registry shouldn't ask the real user manager about runners.
  The children get no stdin. The lane still shares
  the owner's Muse home, because an isolated home would have no
  credentials to echo with; that's the drill's stated reason for fixed
  prompts, and this slice doesn't change it.
- One JSON object per command, judged whole. A repeated key, a
  non-finite constant or float (`1e999` included), nesting past what
  the walk after the parse can hold, an integer past the converter's
  limit, raw bytes that aren't UTF-8 or a document that isn't an
  object refuse by name instead of standing in for evidence, and
  both streams are captured under a cap while the command runs. The
  deadline for a wait is monotonic and each status gets only what's
  left of it, so a command that hangs can't stretch the wait to twice
  its promise, and a null wrapper refuses at once because the start
  had already waited for the control socket.
- Success is one `headless-muse-drill/v1` document either way,
  because that evidence is what somebody pastes into the issue, and
  `--json` only adds a `headless-muse-drill-error/v1` document
  carrying the same words stderr got, both ends of a long refusal
  included. Only the exact flag before `--` earns that document for a
  line the parser refuses itself, and a `--json` standing where a
  value belongs isn't the flag, while an abbreviation the parser
  finished still runs. Exit 0 means every check held, the lane
  stopped and the root went away when `--clean` asked; exit 1 means
  the live drill, the stop or the cleanup didn't hold; a bad command
  line or setup and output that can't be written are exit 2, the help
  included; an interrupt is 130 and a SIGTERM 143, each after the
  same stop attempt an ordinary failure gets. There's no `adv` and no
  `-C`, because one throwaway lane under a root the caller names
  doesn't need a tier or a project.

# Acceptance Criteria

The committed cases drive a fake agentctl that answers in the Rust
producers' shapes, under a root short enough for a Unix socket. They
cover a clean drill whose stop precedes its report beside the dropped
environment and the pinned backend, each unchecked-evidence shape
above still stopping its lane, a failed echo, pending and in-flight
cancels in the queue reader's shapes landing, a receipt that moved
between the producer's reads reread in both its shapes, a persistent
receipt error named at the deadline and a held note refusing,
one pending cancel that never lands, dirty doctor at exit 1, a stop that proved
nothing keeping the root, boolean and float spellings of counts in
the status, wrapper, doctor and stop, and signals in the work, the
stop, the removal, setup and the reporting itself, SIGTERM at 143 in
the cleanup positions included. Setup covers every shape of existing root, a
root too deep for its socket, a closed stdout, a binary that can't
run, a model that isn't a name, duplicated and unknown flags doing no
work, the exact `--json` rule, a wait measured on a fake clock, a
command that hangs or prints past its cap, JSON judged whole, and a
full stdout for the help and for evidence whose lane had already
stopped. Most of the behavioural cases failed on the
original code first; the timeout and JSON unit cases name helpers the
original didn't have, so they don't count toward that number. Strict
mypy covers the touched Python and the light checkers are clean, but
the selected 67-step plan is the farm's, a live drill against a built
binary and a live model is still owed whoever lands this, and a gate
in position comes after the farm. No tool version moves, because this
is a repository script rather than shipped agentctl code, and the
commit's No-Version-Bump trailer says so.

## Resolution

[galaxy-preview] The slice landed in
`0351619701fe32faf0fea69711144733fed3d988`, beside the landing delta in
`698faa1e22a8c795d1796f74a899044c5c5cc118` that teaches the drill the queue
reader's pending and in-flight receipt shapes, rereads a receipt that moved
between the producer's reads, names a persistent error at the deadline, and
turns the tab timer off in the drill's own environment. The one admitted gate
is the landing credit, not any standalone farm: run
`1798172592296439842-dec2c309` passed 143 of 143 selected steps on
`c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a` (tree
`ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_headless_muse_drill.py` passed 110
cases, both agentctl shards passed, and `repository.hygiene.signal-targets`
passed beside them.

What stays unverified is live proof, and it's still owed: nobody has run a live
drill against a built binary and a live model. The committed cases drive a fake
agentctl in the Rust producers' shapes, so a green gate doesn't claim a real
harness, a real queue or a real stop. This issue closes because the change it's
about is delivered and gated; a problem the live drill finds is new work, with
this sentence saying plainly that the drill hasn't run.
