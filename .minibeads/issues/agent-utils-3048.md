---
title: 'work-state-state-failures: a work sample sees its own scope and counts only its own tools'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T00:07:41+00:00
updated_at: 2026-12-14T00:07:41+00:00
closed_at: 2026-12-14T00:07:41+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/work_state.rs` is the Rust-only work
sample behind the watcher's tool-blocked, over-expected, background-wait and
stall clocks, and the chat who-probe's transcript gate; `watch-agents` is
Rust-only, so there is no Python twin. The substance is that module, the
background-scope wording in `agent_watch.rs`, the "What working means" guide
section, tests, changelog and version copies. No flag, configuration key,
harness support or matrix cell moves. The audit probed every case below on
the real code at `c3cb1b867`, the local `origin/main` at dispatch and this
branch's base, pipes and the cycle on two-second thread timeouts and a real
shell whose subshell burned and exited included. Held #3046
turn-state-state-failures and #3047 chat-event-sink-state-failures are
excluded: neither touches this module, #3046 touches the watcher and the
guide in other hunks so this lands after it or is rebased around it, and
#3047 overlaps only in changelog and version copies. Related open #2225
agentctl-watch-phantom-background-misses-live-child asked for the harness's
cgroup subtree, which the landed check did not do.

Scope was the harness's exact cgroup or session, nothing else. A harness in
`/lane.scope`, a live in-tree child in `/sandbox.scope`, re-parented work in
that sandbox scope, work in `/lane.scope/gate.scope` and exact-scope work
gave the exact one alone. That is an ordinary shape, not damage: a harness in
a per-slot scope, its real child and tool shell in a separate sandbox scope,
and the tool shell in its own session. A background child that double-forks
out of that tree keeps neither the harness's cgroup nor its session, although
a process still in the tree names its scope exactly, and a gate or sandbox
sub-cgroup was missed the same way. The watcher then called a counted
background shell phantom and suggested a restart, and a restart kills the
work. The other direction was unproved too: a harness and an unrelated
process both in `/`, and both in one `.service` cgroup, each gave scoped live
work, the notice said the counted work was not phantom and listed every such
PID however many lanes shared the cgroup, and a pass re-read
`/proc/PID/cgroup` for nearly every host process, for every agent, every
pass.

A journal was authority for any PID it named. Any process in a tool tree
holding a file ending `/journal.jsonl` supplied steps; the PID was never
proved live, in the tree, a child of the runner or the same generation, and
the runner-children fallback was consulted only when that process kept no
journal. Through `tail -f` holding the journal, a step naming an outside PID
became a rooted step with its CPU, I/O and its bounded command line in a lock
clause, so a stale or reused PID lent another lane's counters to this agent
and quoted its command line although #2290
agentctl-remaining-cmdline-in-output allows a bounded label only for the
sampled tool itself, and a step naming the harness measured the whole harness
tree as a gate step. Two journals each naming `build` with no PID gave one
key twice, which disabled detection rather than just naming: work memory sets
moved when the item count differs from the keyed memory length, which a
duplicate made true on every pass, so stall and auto-interrupt could never
come due while it persisted. A name started twice with both children live and
then one `step_end`, which carries no PID in the real journal, gave no steps;
a tail holding only a test boundary gave none although the dagrun child was
live, because the journal records every test boundary, the sample reads only
its last 8 MiB and keeping a journal disabled the fallback. PID and time went
through `f64` and `as u32`: `-1` became step zero with an infinite start,
`300.9` rooted a neighbour with `NaN`, `4294967296` became the largest PID,
and a dead PID stayed an item with no process.

Counters lost finished children, and shells, pipes and history lied.
`parse_stat` summed only `utime+stime`, so a shell whose subshell burned then
exited, with waited-child ticks in the same stat line, sampled no CPU at all;
tree sums were plain sums and the largest counter plus one panicked in the
test profile. A tool shell was the joined command line split and searched
over four words although true argument boundaries were already read:
`bash script.sh -c later` was a tool, `bash -O extglob -o pipefail -c gate`
and a bash path containing a space were not, and root traversal had no visited
set, so a torn `/proc` cycle was still running at two seconds. A FIFO journal
blocked the tail read and a FIFO step history blocked the watcher before it
started, and a history was held whole. History admitted failed rows: five
failed one-second rows gave a one-second p95, and ten good ten-second rows
plus one timed-out hour gave an hour, so over-expected was first false and
then suppressed; a byte-order-mark header gave no history at all. A stopped
leaf slept in the kernel and a unix stream waited on a network socket. The
Python edition of dagrun runs under an interpreter, so a runner told by its
first word alone would have lost the steps its journal used to supply.

# Design

Scope evidence is every non-root cgroup of a process still in the harness
tree, exact or descendant, plus the harness session. `/` is never membership
and `/lane-other` is no descendant of `/lane`; zombie and in-tree processes
are no scoped evidence. A skipped `scope_unverified` stands for a missing,
malformed or root cgroup of the harness or a process still in its tree,
because work out of that process sits in no scope the sample can name; it is
checked after any live scoped evidence, the unreadable harness case stays
true in the wording, and no restart is suggested from it. Cgroups are cached
once a process in `PassProc`. A notice counts scoped processes, lists at most
eight PIDs with how many more, and says the counted work is not called
phantom rather than proved this lane's.

Live processes are authority and the journal is a naming hint. Only a dagrun
in a tool tree supplies steps, in either edition: its own arguments name the
binary, or a Python script or module, never a script given the word or
`python -c`. Its non-zombie direct children are the steps whether or not a
journal is open, named and dated from a canonical journal start for that PID
in a journal that runner keeps open when one is unambiguous, else the present
unnamed fallback. A `step_end` takes back every earlier start of its name, so
an end after a name started twice proves neither child and both stay live and
unnamed; a start after an end is a new run, and an identical start repeated is
one hint. That absorbs a lost tail, dead, foreign, harness, grandchild and
malformed PIDs, and a `tail -f` holder without needing a PID in `step_end`.
A canonical PID is a positive `u32` string without a sign or leading zero, or
a JSON integer; a time is finite and non-negative or no `started_at` for a
named step, an unnamed one keeping its live child's proved start; a step name
holds no control character. The command is the live child's own. A key carries
PID plus start ticks, one child is one step however a torn table lists it, and
item keys are unique. No size cap is added to a journal beyond the present
tail, because the live child no longer depends on it.

Counters are `utime+stime+cutime+cstime`, a negative waited-child adjustment
being no ticks rather than a vanished process, and tree sums saturate; a live
child is not yet in its parent's waited-child ticks, so nothing counts twice.
The root walk keeps a visited set and the harness is never a tool. Shell
options are parsed from the true argument vector when one can be read, the
joined text only as fallback, stopping at the first non-option and consuming
`-o` and `-O` style values and the long options that name a file or an
emulation, without claiming every shell or a `c` with no command. The
harness's usual `-lc` and `-c` shapes and the existing fixtures stand, apart
from one gate fixture that drew a journal on the shell and now draws the
dagrun that keeps it open.

A journal tail and a step history are opened nonblocking and required regular
through the descriptor, a link to a regular file staying an operator's own
arrangement. No new history size cap is invented, because an operator's
recorded history may be large, but it is streamed rather than held whole, and
a file that fails part way adds nothing beside a proved neighbour. Measurement
rows only make a p95, by the step runner's own rule copied locally because
agentctl has no step-runner dependency: an explicitly falsy `ok`, a nonzero
parseable returncode, an affirmative `timed_out` or `cpu_timed_out`, or
positive `oom_kills` rejects, and silence is accepted. A byte order mark is
accepted. `T` and `t` are named stopped, a unix stream is not called network,
and a generic socket wait or an open socket descriptor names no family. The
guide, changelog and version copies name these terms. Agentctl 0.4.5, the
patch from this base, in every copy.

# Acceptance Criteria

- Sandbox-scope re-parent, gate and sandbox sub-cgroups, exact scope and
  session are scoped live; `/lane.scope-other` and `/lane-other` are no
  descendants, zombie, in-tree and root work are excluded, a root or
  unreadable harness or tree cgroup is unverified with live evidence first, a
  malformed path proves no scope, a shared service cgroup stands as evidence,
  and one pass caches a cgroup. Watcher tests count twelve scoped processes,
  list eight PIDs and four more, and suggest no restart for live, root or
  root-beside-live work.
- Only a runner's non-zombie direct children are steps. A foreign, harness,
  tool, grandchild, dead and zombie journal PID, a journal a `tail -f` holds
  beside or without a runner, and two journals naming no PID invent nothing
  and quote no foreign command line; a name started twice, one same-name end,
  a test-boundary tail, an end and a new start, ambiguous and repeated starts,
  a second journal, every malformed PID shape, a control character, canonical
  string and integer PIDs and finite, missing and malformed times keep the
  live children with unique keys.
- A runner path holding a space and the Python script, module and
  `__main__.py` shapes supply steps; arguments denying the joined line, a
  script given the word, `python -c`, another module and a zombie runner do
  not. A step key stands named or not, and a runner under a step supplies its
  own children.
- Shell arguments pin the usual shapes, `-O` and `-o` values, long options, a
  path holding a space and a command after `--`, and reject a script with a
  later `-c`, values that consume the `-c`, `-- -c`, a `c` with no command and
  no shell at all; the joined fallback reads the same way and a process cycle
  ends on a timed thread. Waited-child and adjusted ticks parse, and CPU and
  I/O tree sums saturate.
- Terminal, generic, network and unix sockets, a pipe, uninterruptible I/O, a
  child wait and stopped and tracing-stopped leaves are told apart.
- Failed, nonzero, timed-out, CPU-timed-out and OOM-killed history rows make
  no p95 beside five measurements and silence, a byte order mark counts, pipe
  and directory journals and histories refuse on timed threads, a regular tail
  and a link to one read, a history damaged part way adds nothing beside a
  neighbour, and a large history is not capped.

# Notes

[spacecraft-preview] Resolution: a work sample looks in every scope its own
tree names and never the root, counts and caps what it finds there, takes gate
steps from a runner's live children with its journal as a naming hint alone,
keeps waited-child CPU, reads shells by their arguments, and lets no pipe or
failed row decide a pass; agentctl 0.4.5 in every copy.

Residuals, named rather than hidden. A shared `.service` or login
`session.scope` cgroup still cannot prove which lane owns a re-parented
process, so #2225
agentctl-watch-phantom-background-misses-live-child should stay open for a
private-scope proof; the first eight scoped PIDs are the lowest, not the most
likely, and a cgroup-v1 host whose first hierarchy is the root reads
unverified. Only the harness session is session evidence, so a tree shell's
own session is named through its cgroup or not at all, and a zombie still in
the tree names its scope. A direct non-shell tool, an `env` wrapper included,
is still indistinguishable from an MCP server, a process can call itself
`bash -c` or `dagrun` in its arguments with no executable proof asked, and an
invalid shell or interpreter invocation can read as one for the pass it lives.
Finished-child I/O and unreadable I/O still have no kernel counter or schema
room, so I/O is the readable sum. The main thread's state can hide a running
sibling thread, a running process anywhere in a tree names no stopped sibling,
a stopped lock waiter keeps its lock clause, and OFD lock rows name no PID. A
dagrun's long-lived helper can read as an unnamed step, as the no-journal
fallback already allowed, a journal past its 8 MiB tail or a deleted journal
names nothing, a damaged journal that lost an end could misname a direct child
that reused its PID because a journal carries no generation, and a process
that vanishes or is reused inside one sample can still be missed until the
next pass. A history's durations are held although its text is streamed, a
duplicate column keeps the first, a quoted row holding a newline is still read
by lines, and an unparseable verdict cell is silence by the runner's own rule.
