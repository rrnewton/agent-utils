---
title: 'private-tmp-cli: the sweep shows its scope first, and a bad proof deletes nothing'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T16:52:47+00:00
updated_at: 2026-12-23T17:24:56+00:00
---

# Description

[galaxy-preview mu-shadow] `scripts/private_tmp.py sweep` is the
private-temp sweeper the neighbouring CLI slices kept leaving for its
own round, because it deletes directories on a timer and its dry-run
shape deserved judging on its own terms. It had no dry run at all, in
fact, and no help or `--json` either: the whole command line was the
one word `sweep`, every failure exited 0, and a broken pipe traced
back after the deleting was done.

Probing it over isolated bases found the reasons this deserved care.
The private base was never judged, so a symlink there deleted
whatever old digit-named directory it pointed at, and an unreadable
base read as a clean host. The owner record was coerced rather than
judged: a boolean pid became pid 1, a string pid and start were
accepted, a negative pid was "gone", a duplicated `pid` key let the
last value override the live process the record was written for, and
a record with a null start deleted a live run's root whenever its
lock was free. One base named for both sweeps was judged both ways,
which is how a locked host-temp root named for a pid this namespace
can't see could die by the 24-hour rule. An unreadable mount table
answered "no mounts", which is the one answer the mount guard never
proved, a root that was a symlink or a file met `rmtree`, a
symlinked record was skipped in silence, and an owner record with no
root counted as a root swept.

A fresh survey picked it as the next slice. Across 647 local branches
with a commit since Dec 18 (635 carrying a delta), the script, its
wrapper and its tests have no overlapping branch at all.
Agent-usage still drags a version copy into the vibe-talk manifest
and lock, build-stamp has fourteen components depending on it, the
profile chart and the interrupt survey belong to dagrun with 117
branches carrying a delta, embedding the guides shares a test file
with 32, and the log archive fetcher is large and privacy-sensitive
enough to want its own round. Gate and validate (79), wrkslots
(174), farmd (205) and agentctl (115) remain crowded. Two shared
lines ride along, the root changelog and the scripts README.

## What changes

- The bare form doesn't move. `sweep` still applies, because the
  daily tick already spells it that way and quietly turning a timer
  into a dry run would stop the cleaning without telling anyone; its
  stdout, stderr and exit for an ordinary sweep are byte-identical
  to the old code's. `--dry-run` shows the scope first and touches
  nothing (it creates no base), `--apply` spells the default out,
  and `--json` prints one `private-tmp-sweep/v1` document naming
  both bases, every root's outcome and reason, and the problem
  count, with a `private-tmp-error/v1` document for a refusal. Only
  the exact flag before `--` earns that document for a line the
  parser refuses, and a line the parser parsed keeps an abbreviated
  `--jso`.
- Exits mean one thing each. Exit 0 means the sweep finished, with
  live and fresh roots kept as they should be; exit 1 means it
  couldn't finish, whether a base couldn't be trusted or read, a
  record or root couldn't be proved, a mount stood in the way, or a
  removal failed, an owner record that outlived its root's removal
  included. Exit 2 is a bad line, bases that overlap, or output that
  can't be written, and an interrupt exits 130 saying the roots
  already removed stay removed. The help names all of it, the
  environment variables and their defaults, and the 24-hour rule.
- The proofs fail closed. Both bases have to be this user's real
  directories that other users can't write in or rename away, and
  they may not overlap in either direction on any path -- the
  command line, the library sweeps gate and validate call directly,
  and root creation all make the same comparison, because the
  production callers were exactly the ones a command-line refusal
  left out. An absent base stays an ordinary empty answer, a valid
  base still sweeps beside an invalid one, and creation judges a
  base the same way before it makes anything, so runs don't keep
  making roots in a place nothing will ever clean. Owner records
  are held to the one shape the writer writes: a regular file of
  this user's that nobody else can write, bounded, one value per
  key with all three keys present, the pid its root is named for, a
  positive integer or null start, and a namespace in the kernel's
  spelling. An empty namespace on either side proves nothing --
  it isn't another namespace -- and an existing pid whose start
  time can't be compared keeps its root, in either direction.
  Roots have to be real directories of this user's named for a real
  pid in ASCII, an owner record with no root goes as a record
  rather than counting as a root, and the record unlink has to
  still name the inode the lock is on. A root has to still be the
  directory that was judged, by device, inode and change time,
  after measuring it and again after the removal re-reads the mount
  table; the access-restoring retry checks on both sides by device
  and inode, since our own partial removal moves the change time.
  Path-based removal can't close the last instant before `rmtree`
  opens the path, and the module says so rather than pretending
  otherwise.
- The mount guard stops shrugging. A table that can't be read, an
  empty table, and a line that can't be judged by the kernel's own
  shape -- numeric ids, a major:minor device, an absolute root and
  mount point, the separator with its three fields -- all keep
  every root and say why, including on the library paths gate and
  validate call, where the callers already treat an `OSError` as a
  kept root. The optional fields before the separator are the
  kernel's to grow, fields split on the one space it writes, and
  lines on the newline alone, because a mount point may carry
  whitespace it never escaped. Mountinfo escapes are bytes, so a
  mount point whose name isn't UTF-8 comes back as itself, and raw
  bytes in base and root names stay strict JSON without colliding
  with the literal text naming them. A dry run judges the table
  too, so the plan doesn't promise a removal the apply would
  refuse, and it lets the owner lock go before it measures a tree:
  a concurrent real sweep shouldn't see a live run where there
  isn't one.
- A stray FIFO where a record should be refuses instead of wedging
  every sweep path, the gate and host-temp activation included,
  because the open no longer blocks before the shape check can run.
  The stderr log is best-effort throughout, so a closed pipe there
  keeps the report and the exit rather than eating both after the
  deleting; the interrupt handler covers the logging and rendering
  as the same output phase, and an interrupt inside the stdout
  write itself exits 130 with no second document after a partial
  one.

## What deliberately didn't change

Private roots still carry no owner record, so the 24-hour sweep still
judges a pid by whether this namespace can see it. Giving every
private root a locked record would close that, but it changes what
every run writes at activation, which is bigger work than the sweep's
command line; the overlap refusal, now on every path, at least stops
the one case where the two rules judged the same directory against
each other. A test may chmod its own root, so a root's mode isn't
judged either -- the base other users can't write in or rename, and
the record they can't forge, are the integrity boundaries, and access
lists aren't judged anywhere here because the mode is what this
module can see. Bytes stay the allocated bytes the sweep could
measure, said as such in the help, because an unreadable corner of a
tree it is about to remove isn't a reason to keep it. Extra keys in
an owner record still pass, since a future writer shouldn't make its
roots unsweepable by an older reader, a differing positive start is
still how pid reuse looks, and another real namespace is still judged
by its lock alone.

A few behaviour changes are worth naming rather than discovering.
`remove_root` on a broken symlink used to return quietly and now
raises an `OSError` every caller already catches. The host-temp base
expands a `~`, as the private base always did, and a user with no home
is an `OSError` rather than a crash -- in the gate too, where naming
the base and sweeping it now sit inside the handler that guards making
the root, since a gate shouldn't fall over its scratch location. A configured base under a
directory other users can write in, without the sticky bit, or under
another user's directory at all, now refuses to sweep or create: a
private activation falls back loudly and a host-temp one refuses,
which is the cost of the boundary being the whole path. Outside the
ordinary sweep the lines do move, intended: a root with no record now
logs in name order rather than after the sweeps, and the mount and
unreadable-record messages changed their wording.

## Evidence and what's owed

The tests drive isolated bases only; no case touches a real base, and
nothing mounts anything. The first twelve new cases were watched
failing on the original code together, documents read back as a
strict caller would, and a committed golden case now pins an ordinary
sweep's whole stdout, stderr and exit, with only the allocated bytes
measured from the fixture because those are the filesystem's to
choose.

A cold review of the first commit returned changes, and this is that
round: the FIFO hang, records tied to the root they prove, library
overlap, the identity window through the removal, the closed stderr,
the mount-table shape, the golden ordinary sweep, and the smaller
things beside them. Its sharpest catch was that the new fixtures
encoded the unsafe shapes themselves -- a root `101` with an
unrelated dead pid and an empty namespace -- so most cases never
exercised the pid verdict; every fixture now has the writer's real
shape, and the record cases are built around this process's own live
root with the correct record beside them as a control. The eleven new or
rewritten cases were watched failing on the reviewed commit for
behavioural reasons, the golden case passing there as it should. The
delta review then found the fixtures still weren't the writer's shape
where the mode was concerned: under a group-writable umask every
fixture record landed 0664 and the boundary test's own ancestors
0775, so seventeen cases failed on proofs that were right to refuse
them. Records now go through a helper that creates them 0600, the
directories above a base are made 0700, and the whole file passes
under umasks 002 and 000 beside the ordinary 022, with a gate case
whose bases can't be named at all. Touching the gate's caller moves
the selected plan from 79 steps to 97, because the shared component
tests come with it. The
farm stays held until a delta verdict exists; its selected validation
remains the real proof for the neighbouring infrastructure tests and
the whole-tree types step, and a gate in position is owed after it.

The number was surveyed rather than inherited, twice. The first
survey picked 3400, but concurrent slices committed #3400
document-bookmarks, #3401 bridge-warnings-auto-read and #3402
suite10-typed-assignments while this one was being written, so this
is #3403 private-tmp-cli: a fresh survey across 2,158 refs found
issue files running through 3402 with exactly those two 3400s, no
commit message citing 3403, and none of the 606 worktrees carrying a
3403 file. The renumber moves only this issue, the changelog numeral,
a test comment and the commit body; the script didn't change. That
survey is local, so publication wants the same recheck.
