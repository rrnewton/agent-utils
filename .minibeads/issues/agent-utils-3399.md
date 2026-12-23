---
title: 'sweep-test-mounts-cli: the dry run answers --json, and a bad line releases nothing'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T16:34:25+00:00
updated_at: 2026-12-24T02:50:26+00:00
---

# Description

[galaxy-preview mu-shadow] `scripts/sweep_test_mounts.py` is the sweeper
the neighbouring CLI slices kept leaving for its own round, because it
unmounts and detaches things with sudo and its dry-run shape deserved
judging on its own terms. It already had the right default — a dry run
that prints every proof — so this slice doesn't move that plan, the
proofs behind it, or any exit an operator already knows. What didn't
conform was everything around it: `--json` didn't parse, the help named
no exit, `--self-test --apply` quietly dropped the apply, and a child
inherited both streams, so sudo's chatter would have stood wherever it
liked in any document a caller tried to parse.

Probing the edges over fake tables found worse than chatter. No age is
under NaN, so `--min-age nan` verified a root modified a minute ago,
and a negative age did the same by arithmetic. A bare `sudo` ran a
planted binary in the current directory when PATH was empty or began
with an empty entry. The log was first opened after the first umount
ran, which meant a log that was a directory left an action done, a
traceback, and no record of either, while a release counted as gone
whenever sudo exited 0, even over a mount and a device that were both
still there. A loop number reused between the plan and the recheck
could release a device the plan never showed. An unreadable test root
and a gone one were the same `None`, and neither appeared in the
proofs at all; a missing `/sys/block` read as a clean host, a missing
`/proc` traced back, and a backing file with a raw byte did the same.

A fresh survey picked this as the next slice. Across 646 local branches
with a commit since Dec 18, the script has no overlapping branch at
all, and no caller in the repository spells its flags: its own
self-test step, the component manifest, and two comments in the pytest
shard runner are the whole list. The private-temp sweeper is just as
disjoint, but it deletes directories on a timer and wants a round of
its own rather than half of this one. The profile chart and the
interrupt survey belong to dagrun, where 117 branches carry a delta,
embedding the guides shares a test file with 32, build-stamp still has
its dependents, and the checks residue shares its guard test with the
check-help slice. Gate and validate (79), wrkslots (174), farmd (205)
and agentctl (115) remain crowded. This slice does touch two shared
lines everyone touches, the root changelog and the scripts README
(which didn't list the sweeper at all), beside one registration line
in the component manifest, because the new test file has to be owned
by somebody.

## What changes

- The text plan keeps its shape: same RELEASE and LEAVE lines, same
  summaries and the same exits, with ordinary release-or-leave decisions
  checked identical against the old code across the dead, live, fresh, foreign,
  garbage and not-a-fixture shapes. Two proof lines stop claiming more
  than was checked, though — a backing path carries the root's name
  rather than proving inode identity, and the process scan names the
  readable references it can actually see. `--dry-run` spells out
  the default, `--json` prints one `sweep-test-mounts/v1` document
  carrying every temporary-directory device, the counts, the log lines
  an apply wrote and the error that stopped it, and a refusal before
  anything ran answers one `sweep-test-mounts-error/v1` document with
  the same words stderr got, usage errors included. Only the exact
  flag before `--` earns that document for a line the parser refuses,
  so `--log=--json` stays a log, while a finished parse keeps an
  abbreviated `--jso`.
- The whole line is judged before any table is read. `--min-age` has
  to be finite, at least 0, and finite in seconds too (zero stays an
  operator's explicit answer); `--apply` won't stand beside
  `--dry-run`; `--log` belongs to `--apply` and is expanded there too, so an
  unknown user is a bad line rather than a traceback; and `--self-test`
  takes no other flag but `--json`. Exit 0 means the plan held or every
  verified device was released or skipped on a fresh proof, exit 1
  means the sweep couldn't finish, and exit 2 is a bad line or output
  that can't be written.
- An apply proves what it needs before it touches anything. Sudo,
  umount and losetup all resolve to an absolute path, with the
  platform default standing in only where PATH is unset, because an
  absolute sudo handed a bare `umount` hasn't proved what runs as
  root — without `secure_path`, sudo searches the caller's PATH.
  The two privileged helpers also get `/usr/sbin` and `/sbin` behind
  the absolute PATH entries, since the platform default has no sbin
  in it and losetup commonly lives only there, so resolving it through
  the caller's PATH alone refused a timer, a cron job and every other
  no-sbin caller. Sudo gets no such fallback, which keeps an empty
  PATH refusing overall, and what's proved is the absolute path that
  runs rather than that it's the system's, because a writable
  absolute entry ahead of the system directories can still supply a
  program. The
  log is opened, parent created, before the first device, and a text
  plan that can't be written stops the apply at the last point where
  nothing has run; an apply with nothing verified needs neither a
  program nor a log. Each device is proved again from the live tables
  and required to be the device the plan showed, and then the tables
  are re-read immediately before every single command, since identity
  used to end at that recheck and a swap during one sudo child could
  hand the next command a foreign mount or a reused loop number. Each
  command needs the same backing file and no mount the verified
  verdict didn't list, copies counted; a point may carry only this device's mounts,
  because umount takes the topmost one and the table doesn't say which
  that is, and the detach needs no mount of the device anywhere. A
  check-to-exec race remains, but it spans the exec rather than a
  child. A stacked duplicate gets one umount per copy, children inherit
  no stream at all and are drained as bytes with only their opening
  kept, and a release counts only once the tables say that identity
  went, in either exit direction.
- The log is an audit trail rather than a recollection. An intent line
  with the proofs goes in before each child and its outcome after, so
  an interrupt during a child doesn't leave the file empty, one before
  any child says none had started, and a log that can't take the intent
  stops the sweep before the child runs. Planned copies are accounted
  for one by one as well, because detaching our own device after a
  foreign mount replaced ours was right while saying nothing about
  that point wasn't: a copy that's already gone at the recheck or when
  the tables are re-read gets a line naming the point and what stands
  there now, whether somebody removed it, a stranger took its place,
  it vanished beside the copy our own umount took, or the whole device
  went first. A device somebody else already removed is a logged skip
  instead of a release this sweep didn't do, a loop number now attached
  to something else is named as still attached rather than gone, and a
  backing file that changed during a child says identity isn't proven
  — deleted, renamed or reused — instead of claiming the one answer
  the code hasn't proved. A refusal partway through still carries the
  counts, the log path and its lines in the one document.
- The proofs fail closed where they used to shrug, one entry at a time
  as well as a table at a time. Only a missing backing file means
  detached, a mountinfo line nobody can parse refuses rather than
  turning a mounted device into an unmounted one, and an empty
  mountinfo, `/sys/block` or temporary-directory list isn't a clean
  host. A `/proc` listing no process refuses where there's a root to
  prove; with no roots it proves nothing, so it refuses nothing
  either. Every view a device was actually observed at passes its
  own age and process proofs, because the suffix rule that recognises
  a bind view is a name match: a process standing in that view used to
  hide, and a fresh second pytest session inherited the first one's
  age. The root itself has to be a readable directory opened without
  following a link, since a mode-000 directory, a regular file and a
  symlink all aged happily before, and the fixture component has to
  stand below the root rather than in a `TMPDIR=/tmp/worktrees` prefix.
  Mountinfo escapes are bytes, so an escaped UTF-8 name comes back as
  itself, while controls, line separators, bidi characters and raw
  bytes are all escaped wherever they're shown, without colliding with
  the literal text naming them. A sweep also refuses to run in a
  wrkslots box, judged by wrkslots' own `box_kind()`, because
  `/sys/block` names the host's loop devices while the mount table
  there describes the box's mounts, and a host mount could look
  unmounted; the self-test still runs anywhere.

## What deliberately didn't change

The backing-file check still accepts a path carrying the root's name
below some other prefix, and a deleted backing file still counts
wherever it stood. That looks loose until you read a live host, where
the kernel spells backing files relative to their file system — a real
slot image appears as `/work/.../slot.img`, not under the home directory
that names it — so requiring the root's own views would refuse the
very leftovers #1064 test-temp-and-mount-leaks exists to clear. Tightening
it honestly wants inode identity against the mount, which is bigger work
than a CLI slice. Processes this user can't read are still invisible to
the reference scan for the same reason they always were, so the proof
covers the test runners that could have left the root, not every user on
the host. There's still no timeout on sudo either, since killing a sudo
whose root child keeps running would leave the log claiming less than
the truth; an interrupt ends the child it can reach and exits 130 saying
whether a child had started, since the root half of one that had may have
kept running. A
grandchild that keeps a child's pipes open can still delay the sweep by
the join timeouts, the box refusal still inherits `box_kind()`'s own
trust in the environment, and an unmounted leftover whose backing file
the kernel spells relative to its file system is still missed. Those
are the efficacy side of questions this slice didn't reopen.

## Evidence and what's owed

The tests drive fake tables in the real shape — devices by name, and
every mount with its source — a counting child runner that swaps those
tables inside a child, and real children a case wrote; nothing mounted,
unmounted or detached anything, and no case ran a real sudo. The program
resolver is the exception to the fakes, and deliberately so, because a
fake that answered `/usr/bin/losetup` is what hid losetup living in sbin:
a committed case drives the real resolver with a PATH that has no sbin
and with PATH unset, resolving the programs without ever running them.
The first fourteen cases failed on the original code, the cold review
that followed them found identity ending at the recheck, along with the
bare umount, the inherited stdin, the empty interrupt log and the views
the proofs never looked at, and the delta review after that found the
sbin resolution and the silent skipped point. The file passes 26 cases
now, beside adversarial probes over the neighbouring shapes. A further
delta review
comes before any farm run, the farm's selected validation is the real
proof for the neighbouring infrastructure tests and the whole-tree
types step, and a gate in position is owed after it. The private-temp
sweeper is still its own round.

The number was surveyed rather than inherited. Across 2,139 refs, issue
files run through 3397, no commit message cites 3399, and none of the
592 worktrees carried a 3399 file; 3398 was already taken by an
uncommitted worktree, which is why this isn't 3398. That survey is
local, so publication wants the same recheck.
