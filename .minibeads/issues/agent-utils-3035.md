---
title: 'unit-cleanup-survivors: a stopping service rescans its whole unit, bounds its unmount tool and detaches any mount still listed'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T19:05:45+00:00
updated_at: 2026-12-13T19:05:45+00:00
closed_at: 2026-12-13T19:05:45+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/unit_cleanup.rs` keeps a stopping
`watch`, `watch-agents` or `chat run` service out of systemd's 90 s
stop timeout (#870 agentctl-service-slow-stop): the termination guard
calls it with a 1 s grace and a clean stop with 2 s. It is Rust-only,
because the Python edition has no `fusermount` or `cgroup.procs`
counterpart. It signalled processes and unmounted file systems from
one snapshot, with no deadline on the tool it ran. A scratch red probe
of the real module on the base, fake cgroup, `mountinfo` and where said
`proc` trees around real children the probe spawned, showed every
case below.

One direct snapshot decided everything. Only the unit root's
`cgroup.procs` was read, which in cgroup v2 lists only processes
directly in that cgroup, so a helper in a delegated, sandbox or
wrapper subcgroup was invisible and the cleanup reported success over
it; and waiting filtered the original list, so a supervisor that
restarted a worker on SIGTERM, or any fork during either grace,
produced a process that got neither SIGTERM nor SIGKILL. systemd then
waited out its stop timeout for exactly the processes this module was
written to end, and the log named none of them.

The unmount tool had no deadline: `Command::output()`, no timeout,
unbounded standard error, and a grandchild holding the pipe keeping it
waiting after the tool itself exited, once per process-mount pair. A
deadlocked FUSE connection or a hanging tool on `PATH` held the stop
past every budget above it, in the guard path as well as the clean
one. Any `fusermount3` failure also fell through to `fusermount`,
overwriting the error, so a real `Device or resource busy` was
reported as `fusermount: No such file or directory` on a host with
only the first tool, and an empty standard error became an empty
error.

A dead mount stayed when its daemon was not in the killed list. The
lazy detach iterated only the mounts of processes that needed
SIGKILL, so if the clean unmount was busy and the daemon then died on
SIGTERM nothing detached the mount, whether a stubborn client was
killed or the killed list was empty and the function had already
returned. The comment claiming the clients were gone was also false
when a client had ignored SIGTERM: its grace expired, it did not exit.
Naming a mount made a client its daemon, because a daemon was any
member with an argument exactly equal to any FUSE mount point on the
system: a helper passed its mount directory was spared the first
SIGTERM, two such processes unmounted one mount twice, and a process
naming another bridge's mount could get a mount this unit does not
serve unmounted under its real daemon, while a daemon whose arguments
name no mount was never attributed at all.

Unreadable was nobody. A `cgroup.procs`, a member's `stat` or a
`mountinfo` that could not be read all read as empty, so `hidepid` or
another uid made the stop log say `none` over a live process never
signalled. Signals went to bare pids read seconds earlier, a changed
start time still the same member, every `kill` error discarded
including `EPERM`, and after SIGKILL nothing re-read the cgroup, so
the log said `killed:` over a D-state or other-uid member still
present. Smaller: `comm` reached the log raw, ESC and all,
`INVOCATION_ID` need only be present, empty included, and duplicate
pids and mount paths were not deduped. The guides promised no dead
mount stays behind and the log names every process that needed
SIGKILL, neither of which the above kept.

There could also be two cleanups at once. The termination guard did
not recheck `done` after its deadline, and a main thread that returned
during the guard's cleanup ran the clean cleanup unconditionally, each
call tracking mounts only for itself. Once both rescanned, each found
the other's unmount tool in the cgroup, naming the mount but holding
no FUSE descriptor, and signalled it as an ordinary client, so a slow
lazy detach could be killed by a call that had never attributed its
mount and the dead mount stayed.

# Design

Substantively `rs/agentctl/src/unit_cleanup.rs`, the guard's recheck
of `done` after its deadline in `rs/agentctl/src/agent.rs`, plus this
issue, the changelog, the version copies and the watch and chat guide
sentences that promise the protocol. Every public signature is kept
(`SURVIVOR_GRACE`, `log_unit_processes`, `end_unit_survivors`) and no
new flag, config, unit property or cadence grows; one process-wide
cleanup mutex does, because the guard and the clean stop are two calls
into the same cgroup. Who may run this is not widened: the
`service_cgroup` gate stays, apart from refusing an empty
`INVOCATION_ID`, and a main process that moved itself into a
subcgroup still gets no cleanup rather than a destructive guess at its
unit root.

- One cleanup at a time. `end_unit_survivors` holds a process-wide
  mutex for the whole protocol, at a private seam a test can give its
  own lock, and the guard rechecks `done` after its deadline. The
  second call waits rather than skips, so a guard that arrives during
  the clean cleanup cannot end the process in the middle of it and then
  rescans what was left, and a main thread returning during the guard's
  cleanup simply waits until the guard ends the process. A poisoned
  lock is taken anyway, since a panicked cleanup leaves the unit still
  to end.
- A recursive, honest snapshot. A private `Snapshot { members,
  problems }` walks the unit cgroup and its subdirectories iteratively,
  sorted, never following a link; a subdirectory without
  `cgroup.procs` has vanished or was never a cgroup, any other read
  error is a named problem, and a missing root is an empty unit.
  Positive pids only, deduped, this process excluded, a malformed token
  a problem. A member whose `stat` is unreadable or unparsable stays a
  member, name and state `?`, no start time, listed and signalled and
  dropped by the next scan if it had in fact exited; `stat` also gives
  the start time, names have controls replaced and are capped, and an
  unreadable `mountinfo` is a problem, not no mounts. Problems are
  deduped across the whole cleanup and each logged once, and
  `log_unit_processes` logs them too. A zombie is listed but not alive.
- A daemon holds the FUSE device. Argument attribution is kept, deduped
  per member, but only for a member holding a descriptor to the FUSE
  device or whose descriptor directory cannot be read; a readable one
  with no such descriptor is a client, whatever its arguments name.
  Descriptors are scanned only for members with an attributed mount,
  and the device is a private `System` field, `/dev/fuse` live.
- A rescan protocol. Identities `(pid, start time)` already sent
  SIGTERM and SIGKILL, every mount ever attributed and the problems
  seen are tracked. One grace terms each live non-daemon not yet
  termed; then the clean unmounts; then one grace only when its first
  scan holds a live process not yet termed, so a stubborn client alone
  never waits a second grace, terming every un-termed live process as
  it appears; then SIGKILL verified by rescanning over half a grace,
  new arrivals included; then the lazy detaches; then a final scan
  naming whatever live process is still present. A private outcome
  (`killed`, `still_present`, `problems`) replaces the bare vector, and
  the log says `killing:` before the signal and names the survivors
  after it, never `killed:` on hope. The phase budgets total four and
  a half graces at worst, plus scans and a failed tool's short fixed
  error drain, against an unbounded tool before.
- Identity-checked signals. A pidfd is opened at signal time, `stat`
  re-read after the open and a known start time that has changed or
  cannot be read back refused. `ESRCH` is a process already gone;
  `ENOSYS` falls back to a bare `kill` only when the start time is
  known and still matches, an unknown identity on such a kernel logged
  and left to systemd. Every other signal error, `EPERM` included, is a
  problem naming the process, once per identity and signal.
- One bounded tool, distinct mounts, a shared budget. The clean and
  lazy phases each get one grace in total: distinct attributed mounts
  still in the mount table, sorted, each tool given only the remainder
  and a mount the budget never reaches logged as not attempted. The
  runner is the progress-metric shape file-locally: its own process
  group, `try_wait` polled to the deadline, the group killed past it
  and after exit, standard error drained, for at least a short fixed
  drain even at the budget's edge, but capped at 4 KiB and stripped of
  controls, the exit status named when it said nothing. `fusermount`
  is tried only when spawning `fusermount3` answers not-found, so a
  busy answer survives, and the tool names are a private parameter.
  The lazy detach is attempted for every attributed mount still listed
  after the kill phase that the shared budget reaches, whoever died
  how, and one it never reaches or the tool cannot take is named.
- The guides move in the same commit, and there is no harness-matrix
  change, since no harness support moves.

# Acceptance Criteria

- Module tests only, real children the test spawned, fake cgroup and
  `mountinfo`, no environment mutation and no real FUSE mount: a member
  two subcgroups down beside an unfollowed link; a process added during
  the first phase by a thread, gone by the unmount, and one added by
  the unmount stub itself, termed in the second; the busy shape, a
  stubborn client and a daemon dying on SIGTERM, ending in exactly one
  lazy detach, and the empty-killed-list variant.
- A client naming the mount without the FUSE descriptor termed in the
  first phase while the daemons holding it are not, two daemons on one
  mount unmounted once, an unreadable descriptor directory keeping its
  attribution beside a clean name, malformed pids and an unreadable
  mount table named; an unreadable `stat` member still signalled and an
  unreadable `cgroup.procs` named beside a healthy sibling; a changed
  start time refused at signal time with the child left alive.
- The tool runner against scratch scripts that hang, exit busy with no
  fallback present, are missing before a working fallback, say nothing,
  spew past the cap and leave a grandchild holding the pipe, plus a
  shared budget leaving a second mount named and unattempted; an
  unkillable fake `D` member in `still_present`, not only in `killed`;
  a stubborn client alone not waiting the second grace, on a generous
  bound; and two concurrent cleanups on one lock whose second call does
  not reach the unmount stub while the first is held in it, then finds
  the mount gone. The existing three tests keep their assertions,
  adapted only for the FUSE-descriptor seam and the outcome type.

# Notes

[spacecraft-preview] Resolution: cleanups are serialised
process-wide, so the guard and the clean stop never signal each other's
unmount tool, the unit is rescanned recursively at every phase with
unreadable evidence named, a readable FUSE daemon must hold the device,
signals are pidfd-checked and, when known, start-time-checked, each
unmount phase is one bounded shared budget over distinct mounts with
the tool's own error kept, any attributed mount still listed is given
a lazy detach under that budget with an unreached or failed one named,
and the log names who is being killed and who is still present;
agentctl 0.3.21 in every copy, with the watch and chat guides saying
so and no harness-matrix change.

Residuals, named not hidden. The gate is still `INVOCATION_ID` plus a
parent whose name is `systemd` plus a `.service` cgroup: an orphaned
descendant reparented to the manager, or a control process, can look
like the main process, and a main process in a subcgroup, a cgroup
namespace, a cgroup2 mount elsewhere or cgroup v1 gets no cleanup at
all. Proving the main process wants the manager's own answer and is a
separate slice; systemd's timeout is the backstop either way. A daemon
whose arguments name no mount, a zombie daemon, a mount in another
mount namespace and an overmount under a detached path still leave a
mount unattributed or behind; a member with an unreadable descriptor
directory keeps argument attribution, so the external-mount case
survives for other-uid and `hidepid` members, and a daemon serving one
mount while naming another attributes both. A process arriving during
the lazy detach, or after the final scan, is logged at best and left
to systemd, and one arriving in the kill phase gets SIGKILL without a
grace of its own, in a unit already stopping. The cleanup still runs
whatever `KillMode` the unit declares; honouring `process` or `mixed`
wants the manager's properties and is not this slice. A D-state or
other-uid process can still hold the unit to the stop timeout, now
named instead of reported killed, a tool in uninterruptible sleep can
still hold its own wait after its group is killed, and with it any
cleanup waiting on the lock, the scans and a failed tool's error drain
add their own small time to the four and a half graces of phase
budgets, and a mount a shared budget never reaches, or a failed or
D-state tool leaves, is named but can still stay behind. The cleanup's
own unmount tool is a unit member while it runs: serialisation keeps
the other cleanup from signalling it and its group is killed past the
budget, but a tool that setsids away from that group is only caught by
the next scan, as a new arrival, and killing the group after the leader
is reaped leaves a very narrow window in which a reused process-group
id could be signalled. A member with no known start time is bounded by
its pidfd alone, so a pid reused between the scan and the open is
signalled unchecked, and a signal that fails transiently, such as
`EMFILE` on the pidfd, is named once but not retried for that identity
in that phase.
