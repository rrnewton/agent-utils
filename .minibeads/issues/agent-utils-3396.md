---
title: 'host-image-cli: --json names the row, and a bad line mounts nothing'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T15:52:49+00:00
updated_at: 2026-12-23T16:19:11+00:00
---

# Description

[galaxy-preview mu-shadow] `scripts/host_image.py` already answered
JSON, because #3111 host-storage-images designed the row for a caller
rather than a person, so this slice doesn't move that row, the legacy
refusal or the silent default unmount. What didn't conform was
everything around it: `--json` itself didn't parse, the help described
no argument and no exit, and a child could stand its own chatter in
front of the document. That last one wasn't hypothetical. Probing a new
image with a fake fuse2fs put the real mkfs.ext4's deprecation line and
the child's stdout ahead of the refusal, so the one stream a caller
parses wasn't one document at all.

Probing the edges found the same shape the neighbouring slices kept
finding, a script that acted first and judged later. The flat parser
accepted every flag for every command, so `doctor --size-bytes -5
--request-bytes 99 --fuse2fs /nope` succeeded while reading none of
them, and an unmount took a size just as quietly. A mount ran
`fuse2fs -V` before it looked at the size, so a line it was always
going to refuse still started the binary somebody named, and the version
check believed prose carrying the words and a run that exited 1 while a
byte that wasn't UTF-8 traced back. A corrupt image, a wrong-sized one
and an absent unmount each left directories or a lock file behind,
because the directories and the lock came before the checks. A mount
point that was a file, an image parent that was a file, a lock that was
a directory, a symlink loop, an unreadable image and a size past what a
file system carries all traced back, a planted `fusermount3` in the
current directory was reachable through an empty PATH entry, a busy
unmount threw away the child's reason, and a fusermount that said
success was believed without anyone looking at the mount table again.
Nothing checked a write either, so a full stdout raised and the help
exited 0 for text nobody got.

A fresh survey picked this as the next slice. Across 634 local branches
with a commit since Dec 18, the script and its tests have no overlapping
branch at all, and no caller in the repository spells its flags: its own
test, the #3111 host-storage-images issue and the component manifest are
the whole list. The older `vt-page/host-image` branch from Dec 15 isn't
forgotten work, since main's script already matches it and its tests
have moved past it. The profile chart and the interrupt survey are just
as disjoint as files, but both belong to dagrun, where 113 branches
carry a delta, so neither selection would be a slice; embedding the
guides shares a test file with 32 branches, build-stamp still has
fourteen dependents, and the checks residue shares its guard test with
the check-help slice. The two sweepers delete things, so their dry-run
shape still gets its own round, and gate and validate (78), wrkslots
(174), farmd (205) and agentctl (115) remain crowded.

## What changes

- The bare row doesn't move: same keys, same order and the same exits,
  with the legacy `{"ok": false, "refusal": ...}` at exit 3 and a silent
  default unmount beside it. `--json` names the answer `host-image/v1`
  with the command next to that row, unmount included, and a refusal
  answers one `host-image-error/v1` document carrying the same words
  stderr got, usage errors included. Only the exact flag before `--`
  earns a document for a line the parser refuses, so `--owner=--json`
  stays an owner, while a finished parse keeps an abbreviated `--jso`
  for the checks after it. Flags before the command and the old
  abbreviations still parse, which is why the parser stays flat and
  judges applicability itself rather than growing subparsers that would
  refuse spellings callers may already use.
- The whole line is judged before anything writes, runs or locks. A flag
  the command doesn't take, an empty owner or path, a missing size or
  request, a byte count past 9223372036854775807, a home that doesn't
  exist, overlapping image, mount and lock paths, a corrupt or
  wrong-sized image, an image that isn't a regular file, a mount point
  or ancestor that isn't a directory, a lock that isn't a regular file
  and an image still in use all refuse with the tree exactly as it stood.
  The same checks run again under the lock, where cooperating operations
  can't move the world between the reads. Admission judges its numbers
  before it reads the filesystem, and an image nobody can stat isn't an
  absent one any more.
- Children never inherit a stream. fuse2fs, mkfs.ext4 and fusermount are
  drained as bytes with only their opening kept, a timeout ends the
  whole process group, and a failure carries the child's own words in
  the refusal instead of dropping them. The version is read the way
  fuse2fs prints it, its own line starting a line on stderr beside
  libfuse's on stdout, and only from a run that succeeded. Only absolute
  PATH entries can supply fusermount, since an empty or relative one
  names wherever the caller happened to stand. An unset PATH takes the
  platform default `shutil.which` would use, `confstr(CS_PATH)` and
  then `os.defpath`, so a unit or a timer that doesn't set it still
  finds the system fusermount, while a PATH set empty finds nothing.
- A mount whose proof fails detaches again and says where it stands, an
  unmount verifies the image is gone rather than believing an exit
  code, and a mounted capacity of zero isn't a physical bound. Every
  table here is read fresh, because slotimage caches the host table in
  a coordinator box and forgets it only inside its own host operations,
  which this script never runs. A fresh table alone wasn't enough
  there, since the child would still act in the box's own namespace
  while the table describes the host's, so mount and unmount refuse a
  coordinator box by name before anything runs and doctor and admit
  keep working from the fresh host table; routing the children through
  the user manager the way slotimage does stays with #3111
  host-storage-images. A slot box doesn't move, because its child and
  its table share one namespace. Names and paths that aren't UTF-8 stay
  strict JSON, with a raw byte and the literal characters naming it
  publishing as two owners. Output that
  can't be written exits 2 whatever the verdict was, the help included,
  stderr stays best effort, and an interrupt ends the child and exits
  130 saying the mount state wants a doctor before you retry.

## Evidence and what's owed

The tests drive the script over fake fuse and fusermount binaries, with
the mount proof faked at the script's own seams where a real mount would
be needed, and the new-image case goes through the host's real
mkfs.ext4 where it has one because that chatter is the bug. All nine new
cases failed on the original code first. The cold review then caught
three things the fakes couldn't see -- the cached coordinator-box
table, a mount ancestor that isn't a directory, and an unset PATH --
so three more cases failed on the reviewed code before their fixes,
the coordinator one through the real `mount_state` with the cache
preset against a fresh host table both ways rather than a fake of
either; the file passes 17 on the gate's Python 3.12. Nothing here has
mounted a real image, detached a real mount or migrated a lane, and
#3111 host-storage-images still owes that measurement on its own
terms. A delta review of the cold review's three fixes comes before
any farm run, the farm's selected validation is the real proof for the
neighbouring infrastructure tests and the whole-tree types step, and a
gate in position is owed after it.

The number was surveyed rather than inherited, twice. The first survey
picked 3395, but a concurrent slice committed #3395 gate-cpu-caps while
this one was being written, so this is #3396 host-image-cli: a fresh
survey across 2,134 refs found issue files running through 3395 with
exactly those two 3395s, no commit message citing 3396, and none of the
586 worktrees carrying a 3396 file. The renumber moves only this issue,
the changelog line and the commit body; the script and its tests didn't
change. That survey is local, so publication wants the same recheck.
