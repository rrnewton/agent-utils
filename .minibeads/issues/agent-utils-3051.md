---
title: 'kill-pid-state-failures: a thread is not a process, an unproved unit list refuses, and the log opens before the signal'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T02:09:42+00:00
updated_at: 2026-12-14T02:09:42+00:00
closed_at: 2026-12-14T02:09:42+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/kill_pid.rs` and
`py/agentctl/killpid.py` are the #1420 guarded-kill-pid guard in both
editions: the direct `kill-pid` command and, through
`run_kill_pid_as`, the team driver's `kill-pid` action. The audit
probed every case below on the real code at `2c7238082`, the local
`origin/main` at dispatch and this branch's base, fakes and its own
threaded children only; no real process was signalled and no real user
manager was contacted in a test. Held #3049
chat-lookup-state-failures and #3050 stopping-recovery neither touch
kill-pid; this overlaps them only in changelog and version copies, and
the driver's namespace and boot-id proof and its reason map need no
edit. Related #1975 agentctl-team-control-plane, #2290
agentctl-kill-pid-cmdline-disclosure, #2342 agentctl-pane-identity
and #2918 agentctl-team-act-or-queue.

A thread was a process. The snapshot had no leader, so a foreign main
process's thread, which the unit list never names and which has its
leader's command line and directory, was owned by directory, and an
owned thread was owned too. `pidfd_open` refuses a thread with
`EINVAL`, and both editions then fell back to the bare number: on the
audit's own threaded child that delivered SIGTERM to the whole child,
the exact process the failed descriptor could not pin. A gone PID, no
descriptor room and a kernel refusal took the same numeric path, and
PID 2^31 crossed the `pid_t` cast unchecked.

A unit list that could not be read was empty, which is the most
permissive answer. Rust contacted the manager through its seam and
returned empty when the query could not run, exited 1, printed output
that was not UTF-8, listed more than 4096 services, or mixed one valid
block with `MainPID=4242x`, a huge, negative or out-of-range PID, a
garbage line or a missing field; a block with two `Id` values kept the
second, and duplicate units stood. It captured without a deadline, so
a manager still running or a descendant holding stdout blocked past
every probe bound, and it held a whole spew. Python had a deadline and
copied the empty, without the `AGENTCTL_SYSTEMCTL` seam. A foreign
main process in the team's directory was owned in every one of those
shapes, a large host included, and the list was read before the
process, so it aged for the whole guard. In a descendant PID namespace
the manager's host main PIDs were compared with local PIDs, although
the driver already refuses that namespace from `NSpid`.

The log opened after the signal, by path, following a link, unlocked.
A directory, a pipe, a link to `/dev/full`, a read-only registry and a
read-only log each signalled first and failed afterwards as
`log-failed`, and a link to a victim overwrote the victim's privacy
and appended to it. An existing public log stayed public, a torn last
line joined the next record, Python trusted one `write`, neither
synced the directory, and a missing registry was never created, so
the team root was read from an unproved path.

The pinned recheck compared start and the lossy command line alone. A
process that changed directory, cgroup, executable or `comm`, moved
an argument boundary without moving the joined words, or gained an
empty argument was signalled in both editions. A 300,000-byte command
line was cut at 256 KiB in Rust and read whole in Python, although a
lane's prompt can pass that; an unreadable command line was a mismatch
and an unreadable directory was not owned; a real zombie, with the
empty command line it has, was `cmdline-mismatch`. The user manager
was the words anywhere: a renamed manager in its `init.scope` cgroup
was owned by directory, a search for its words and a `--test` run
refused, and the claimed `user@UID.service` branch was dead, because
a `systemctl --user` query never lists that system unit. Herdr was the
same word match: `herdr pane run server` refused, and a renamed
server in its configured unit, which no code read, was owned when the
unit was also a team's.

Configuration was partly invented. A stray `bridges` key and a unit
list in `watch.json` granted foreign units; a wrong schema, duplicate
keys, a non-string, the option-like `--now`, a pipe, a directory,
oversize, or `herdr_unit` in both files where the watch loader refuses
it all read as empty or in part. A nested marked team under this
team's root was owned by prefix, the deleted team root itself was not
owned while a deleted child was, a registry that was a file, missing,
or under a root of `/` stood, and a linked registry mixed its linked
root with the canonical configuration. Python raised an uncaught
signal error where Rust returns `signal-failed`, an empty Rust actor
was empty, and a non-UTF-8 cgroup was lossy in one edition and absent
in the other.

# Design

State is proved in one order in both editions, and every failure
before the signal sent nothing: the signal, expectation and a PID in
the positive `pid_t` range; the registry as one canonical existing
directory whose team root is not `/`, that one path serving root,
configuration and log; the host PID namespace from `NSpid`, with the
host or team-driver remedy named; the configuration; the process;
the unit list; the process again, and the second snapshot judged;
then the log, the final identity and the signal. A thread refuses
`not-a-process` and a dead process `dead-process` in the real
snapshot, before the command line and every fact after it: an
unreadable or past-cap command line or a damaged cgroup never renames
either, stat alone proves a dead process whose status is damaged,
and a dead thread is still a thread when its status proves the
leader. The killer pins a pidfd where the kernel has them and signals
only through it: a refused descriptor is `signal-failed`, and a
numeric signal remains only where pidfds do not exist at all.

The unit query runs in one 30-second deadline in the child's own
process group, both pipes drained in it, 8 MiB of stdout and 64 KiB
of stderr, and the group ends on every path within a fixed
two-second post-kill bound. Rust takes the existing bounded control
runner, whose live supervisor pins the group. Python runs the query
in a trusted single-threaded supervisor that is its only waiter, so
a competing reaper in the parent cannot reap the leader and release
its group number while a descendant holds a pipe, as a
check-then-kill there could never prove: live or zombie, the leader
pins the number until the supervisor has ended the group and only
then reaped it within that bound, and a D-state leader or a failed
group kill refuses naming the uncertain cleanup, never an unbounded
wait. The parent signals no number; an interrupt or a dead parent
closes the supervisor's lifeline and the supervisor ends the group,
and the supervisor's framed result and exit are bounded too. Python
takes the same `AGENTCTL_SYSTEMCTL` seam and harness refusal as tab
gardening, so no test can reach a real manager by forgetting it, and
a child disposition that could vanish without a status refuses
before the child exists. No output is a proved empty list and a
blank one is not a list. Only a newline ends a list, status or
cgroup line in either edition, and status whitespace is one ASCII
set, so a Unicode separator, a carriage return or a vertical tab
cannot make the editions disagree. A list
parses whole or refuses `units-unproved`, naming the cause and never
the raw output: one `Id` and one `MainPID` a block, a plain service
name, a PID that is 0 or in range, no duplicate key, unit or main
process, no garbage, a well formed extra key ignored for a future
`systemctl`, and a cap of 65,536 services that refuses. 4,097
services is a large host and works. No cgroup is salvaged as a unit
list, because a cgroup does not name a main process.

One snapshot is stat, status with its leader, the raw command line
under 8 MiB, directory, cgroup and executable, then stat again at the
same start ticks. The lossy argv, documented expectation and v2 log
fields and digest stand; raw command-line, directory, cgroup, `comm`
and executable bytes are kept by value or digest for the in-process
recheck only, never logged, so boundaries, empty arguments and
non-UTF-8 siblings stay apart and an unreadable fact is never an
absent one. Past the command-line cap or on a read error is
`cmdline-unproved`. The recheck compares leader, start, raw and lossy
command line, exact directory, cgroup, `comm` and executable; state
alone moves on a live process and is not identity.

The manager is the exact program base `systemd` with `--user` first,
or a cgroup naming `user@UID.service/init.scope` for any uid, because
a caller that could signal another account's manager must refuse it
too; the dead listed-unit branch is gone. Herdr is program base
`herdr` with `server` first, or the configured `herdr_unit` main
process, however renamed or also owned. Only a main process is
protected by the unit list: a child in a foreign service cgroup is
judged by its directory, as the contract always was, and a unit this
team names is its own wherever it works.

Only the configuration facts the guard uses are proved, so a typo
elsewhere does not block an emergency kill: `restore.json` schema,
`early_units`, `units` and `herdr_unit`; `watch.json` schema and
`herdr_unit`, with that key in both files refused as the watch loader
does, a null included. Absence alone is empty, a dangling link is
damage, and a present file is a regular file under 1 MiB, read whole
through a nonblocking descriptor with duplicate keys refused at every
depth; unit names use the restore rule. `bridges`, watch unit lists
and future keys grant and block nothing, and damaged relevant state
refuses `config-unproved` naming the file. Timers, scheduled services
and scopes stay foreign: widening ownership to them is a design
choice, not this fix.

Directory ownership is exact path bytes. A `.agentctl` or
`worktrees/slots` marker under the root is this team's only when it
starts at the root; a deeper one is a nested team, and a marker above
the root is the ground this team stands on. The #2342 deleted rule is
adopted deliberately for ownership: one exact ` (deleted)` suffix is
stripped only when `lstat` proves the suffixed path not found, a real
sibling literally named that way is itself, and every other error is
unproved, because a parent recreated as a file would otherwise hide a
nested marker behind its suffix. A home directory root may be what the
operator means and stands, and no private registry is required.

After the guard and before the signal, the log is opened read-and-append
with no follow and no block, proved a regular file with its one link,
created `0600`, an existing file tightened through the descriptor,
and held under an exclusive lock; the registry directory is opened
too, so its sync is proved possible first. A failure there is
`log-unproved` and sends nothing, which the driver maps to refused.
The prepared line, ending a torn last line first, is written in full
after the signal and the file and directory are synced under the lock;
a refusal at the final recheck writes nothing, though it can leave the
private log created. A write or sync failure keeps `log-failed`, which
the driver maps to unknown, and says the signal was sent. Python
signal errors are the shared `signal-failed`, an empty actor is
unknown in both editions, and the refusal reasons are the same.

Named residuals. A unit role can change after the list is read,
however it is ordered: a pidfd proves the same process, not the same
role, and a process can exec into a unit's main role in between, so
the guard is not atomic and no guide says it is. Exec keeps start
ticks, so one snapshot read can join two programs; the pinned recheck
compares every fact again, and a change after that is the same race. A
hand-started renamed Herdr outside a configured unit, an unmarked
nested team, a mount namespace's path strings, a same-account swap of
the canonical registry or a configuration file after it is proved, a
stopped log-lock holder, a descendant of the unit query that left
its process group holding a pipe until the deadline, and a Python
unit-query supervisor killed outright, whose query group then has no
waiter who can prove it, all stand. The
direct command carries no boot id, where the team action does, and
its help says so. No inode ancestry, private registry or new flag is
built here.

# Acceptance Criteria

- Both editions pin the same tables and reasons. A foreign and an owned
  thread, a dead process, a renamed manager, a renamed configured
  Herdr, a foreign main process, another team, a reused PID and a
  mismatch refuse and send nothing; a search for the manager's words,
  a `--test` run, `herdr pane`, a foreign-cgroup child judged by its
  directory, PID 0, 1, self and past `pid_t`, a descendant namespace
  and an unproved list keep their answers. Process, units, process
  and the pinned recheck are the recorded order, and every identity
  fact changed alone refuses, state alone excepted.
- Fake `systemctl` cannot run, exits 1 or by signal, hangs, leaves a
  descendant holding or closing both pipes, an interrupt included,
  spews past either cap, prints non-UTF-8, blank, garbage, duplicate,
  missing, option-like, out-of-range and past-cap lists, and each
  refuses; 4,097 services, an extra key and the Python seam work, a
  child disposition that could vanish refuses, and no raw output is
  quoted. A competing process-wide reaper in the Python parent cannot
  reap a leader whose descendant holds stdout, that descendant still
  ends at the deadline, and a group kill that does not end the leader
  refuses bounded naming the uncertain cleanup. U+2028 and U+2029 in
  a unit list and a cgroup, a carriage-return cgroup and a
  vertical-tab status keep one answer in both tables. Real proc
  fixtures pin leader, namespace, non-UTF-8 cgroup, unreadable beside
  absent, a 300,000-byte and an at-cap command line and past-cap and
  unreadable refusals, and a thread and each dead state combined with
  a past-cap or unreadable command line, a damaged cgroup and damaged
  status refuse by name; each edition's own threaded child still runs
  after its pidfd refusal.
- Configuration pins early and late units, a typo elsewhere, future
  keys, stray bridges and watch lists, Herdr in either file, wrong
  schema, duplicates at depth, non-strings, `--now`, both files, a
  pipe, directory, dangling link and oversize. Nested markers, own
  slots and registry, deleted root and child, a recreated parent, a
  real literal sibling, non-UTF-8 siblings and a file, missing, root
  and linked registry keep their answers. The log pins a directory,
  pipe, link, hard link, sealed and read-only shapes sending nothing, a
  victim untouched, a torn public log tightened, a refusal writing
  nothing, short writes, a sync failure that says the signal was sent,
  and a writer waiting under another lock. No refusal, report or log
  carries a command line, and the v2 digest fixture stands.

# Notes

[spacecraft-preview] Resolution: a thread is not a process, an
unproved registry, namespace, configuration, process or unit list
refuses before any signal, the second snapshot and full identity are
judged, and the private log opens and locks before the signal;
agentctl 0.5.1, the patch from this base, in every copy. #3051 was
free at dispatch across 1,313 refs and worktree heads and 987 unique
tips and issue trees, and still this branch's alone at commit.

Verification in the assigned worktree, target and temp, no scratch
output: Rust kill-pid 16 and Python kill-pid 14 passed, the competing
reaper, interrupt, bounded-cleanup, real-proc ordering and separator
tables included; Clippy agentctl all targets with warnings denied and
strict mypy on the changed Python passed. `make validate` first gave
one gate-admission ledger timeout under load, which passed focused,
then passed whole on rerun: 96 steps, none failed or aborted, the
agentctl Rust and Python shards, cross differentials, packages and
hygiene included. The residuals above stand.
