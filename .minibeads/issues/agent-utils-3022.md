---
title: 'services-prune-fail-closed: prune snapshots only on locked, complete evidence'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T15:24:33+00:00
updated_at: 2026-12-13T15:24:33+00:00
closed_at: 2026-12-13T15:24:33+00:00
---

# Description

[spacecraft-preview] `agentctl services prune` is the one services
command that deletes, and its own report contract is that something
that could not be read means nothing was deleted, with exit status 1.
Only two of its five keep sources honoured it: an unreadable unit
blocked the run, and an empty pin blocked it. Everything else failed
open in `rs/agentctl/src/services/prune.rs`, and the applying run took
no lock at all.

An applying refresh holds `ROOT/refresh.lock` try-locked for the whole
run, and global-only turnover takes the same lock. Prune listed
snapshots, discovered units host-wide, read links, pins and rollback
records, then deleted several-gigabyte trees serially with no lock.
A prune that read the records before a refresh created its run
directory, or that was still deleting earlier snapshots when the
refresh swapped a link or restarted a unit onto its target, then
deleted that target on stale evidence: an explicit older snapshot, or
any target under `--keep 0`. For an inactive restore oneshot there is
not even a health check to notice. Its link is repointed and its
definition read back, so the link could end up pointing at a snapshot
prune removed, discovered at the next boot.

A rollback record that could not be read protected nothing. A
`refreshes/` that could not be listed read as no records, directory
entries that errored were flattened away, a run directory that could
not be listed contributed only its name, and a record file that could
not be read was skipped. The run directory's name carries only the
short commit, and the match needs the full commit or the snapshot
path, so the protection lives in the files. One `ROLLBACK.sh` or
`report.json` made unreadable, or a pipe where a record belongs, and
the snapshot that record was the only evidence for was deleted with
exit status 0 and no problem named.

Links and pins failed open the same way. A `links/` that could not be
listed, an entry that errored, and a link that could not be
canonicalized were all skipped, so a link loop or an unreadable links
directory read exactly like a dangling link, and a listed snapshot
that could not be canonicalized never matched. A pin that existed but
could not be read was no pin, because the host read answers `None` for
missing and unreadable alike, a `turnover-pins/` linked at a moved
or deleted directory answered not found for every pin under it, and a
pipe pin blocked prune for ever when production opened it. A global
pin beside a binary that reports no commit, missing, not runnable,
or naming none, protected nothing and said nothing, although
turnover pins that binary whatever it reports.

One live service can also run two snapshots, and prune kept one. The
snapshot a service ran was a first match over binary-or-plugin-home,
so a bridge whose binary is one snapshot and whose `AGENTCTL_HOME` is
another, the mismatch `services list` exists to call out, kept
whichever sorted first and could delete the other while the bridge
ran it, plugin included. The pin check shared the one index.

# Design

Change only `rs/agentctl/src/services/prune.rs`, plus this issue, the
changelog and the version copies. No new flag, config, protocol,
persisted field, directory, schema, or keep source. This is the
evidence contract for the keep set that already exists, not a larger
keep set.

- Lock first, apply only. An applying run holds the existing
  `refresh_lock` from before listing and discovery to the end of the
  run. It is try-locked, so a prune during a refresh refuses by name
  at once instead of parking, and a refresh during a prune refuses
  the same way, in the lock's own wording. A dry run takes no lock, as
  a dry-run refresh does not. The helper creates the root and
  `refresh.lock`, so an applying prune of a root that does not exist
  yet leaves those, as an applying refresh would.
- Rollback records return their problems. A missing `refreshes/` is
  no records, by `symlink_metadata`, so a dangling link or a regular
  file where the collection belongs is a problem rather than an empty
  one. Any other listing error, any entry error, a run entry that is
  not a directory, a run directory that cannot be listed, and a
  record entry that is not a regular file or cannot be read each name
  the path. References still collect from the records that do read,
  and a non-empty problem list already keeps everything, in a dry run
  too, with exit status 1. Type checks follow symlinks, as the reads
  do, so a symlinked record still reads and a dangling one is a
  problem, and a pipe is named without being opened. Records are read
  whole, never through the host read whose silent 4 MiB cap could
  lose the commit at the end of a `report.json`; no cap is invented
  here.
- Links likewise, in a small helper. A missing `links/` is no links;
  other listing and entry errors are problems. A link whose
  canonicalize fails as not found is dangling or vanished and stays
  ignored, because blocking on a stale dangling link would make prune
  unusable until it is removed by hand. Any other canonicalize error,
  a loop or permissions, is a problem. Each listed snapshot is
  canonicalized once before the loop, and one that cannot be resolved
  is a problem instead of a snapshot no link can match. A
  non-matching entry keeps today's behaviour, and the `.UNIT.new.PID`
  crash residue a link swap can leave still protects its snapshot.
- A pin that exists must read. Presence is by `symlink_metadata`,
  then the followed type must be a regular file, so a dangling,
  looping, pipe or directory pin errors by name without being opened,
  and a host read of `None` for a regular file is unreadable, not
  absent. A leaf that answers not found is absent only when the first
  ancestor that is there resolves to a directory, because `lstat`
  answers not found for a dangling symlink above the leaf too: a
  `turnover-pins/` linked at a moved or deleted directory errors by
  name rather than reading as no pin, while a missing collection, and
  a missing leaf in a real or symlinked directory, stay no pin. The
  empty-pin error and wording stay. This is prune's own pin reader;
  turnover's copy keeps today's reading, below.
- A global pin needs a commit. A pin present beside a binary that
  reports none is one problem naming the pin and the binary, because
  prune cannot tell which snapshot the pin protects; fix the binary
  or remove the pin. A commit no listed snapshot has stays no
  problem, and no global binary asked for stays a skip.
- Both snapshots of a service. Every index the binary or the plugin
  home names is returned, each snapshot once, and the live keep and
  each pin keep apply to all of them. The pure part, indices for a
  binary path, an optional home path, and the snapshots, is split out
  so its test needs no service fixture. Reason wording stays, so the
  existing tests' reason assertions hold.

# Acceptance Criteria

- Module tests in `prune.rs`, because unmerged branches touch the
  services test file and the CLI. An empty-host fake and empty option
  tables drive prune whole for records, links, the global pin and the
  lock, with snapshots written the way the existing test writes them.
- Lock: with the refresh lock held in the test, flock being per open
  file description, an applying prune refuses naming `refresh.lock`
  and deletes nothing, a dry run under the same lock still reports
  the plan, and after the lock drops apply deletes the stale snapshot.
- Records: a pipe record file, a `refreshes/` that is a regular file
  or a dangling link, a stray run entry, a dangling or nested record
  entry, and an unreadable record file each block a dry run and an
  applying run with exit status 1, the path named, and the stale
  snapshot still there. The no-permission case is skipped where the
  account still reads the file, so a root test run does not fail it.
  A missing `refreshes/` still prunes, and a readable record naming
  the full commit, through a symlinked file, still keeps it.
- Links: a symlink loop, and a `links/` that is a file or a dangling
  link, block and delete nothing; a listed snapshot that cannot be
  resolved is a problem at the helper; a dangling link is ignored and
  the stale snapshot is deleted; a link to the stale snapshot keeps
  it, swap residue and a non-matching entry riding along.
- Pins: a missing leaf, a missing collection, and a missing leaf in a
  symlinked directory are `None`; a dangling collection (with missing path
  under it too), and a dangling, pipe, directory, looping or regular-but-
  unreadable pin, are errors by name; empty keeps today's error; a reason,
  and a symlinked regular pin, read back. Whole run: a global pin with no
  commit blocks with the stale snapshot kept, no global binary skips it, a
  global pin naming an unlisted commit prunes, and one naming the stale
  snapshot keeps it.
- Indices: binary in one snapshot and home in another gives both, in
  either list order; binary and home in one snapshot gives it once;
  home only, and neither.
- The three existing prune tests should not move: their records are
  regular files, their link resolves, they pass no global binary, and
  apply now also creates `refresh.lock` in a root nothing enumerates.
  If one moves, that is a finding, not a reason to weaken a blocker.

# Notes

[spacecraft-preview] Resolution: `directory_entries`,
`rollback_references` and `link_references` return their problems,
`pin_reason` checks presence and type before the read,
`snapshot_indices` names every snapshot a service runs, and an
applying `prune` holds `refresh_lock` for the whole run, all in
`rs/agentctl/src/services/prune.rs`; agentctl 0.3.8 in every copy. No
guide or help change here, because both are held for the keep-set
slice below, not because they already say this: the services guide
does list the links keep, but the CLI prune help does not mention
links at all, and neither documents the new lock refusal (an error
from `prune`, as a discovery error already was, not the report's
exit status 1) or the new record, link and pin blockers beyond the
unreadable unit. That slice must cover the links keep, the lock
refusal and its exit status, and every blocker, not only its own new
keep sources. Every new blocker names itself in the report meanwhile.
No harness-matrix change, because no harness support moves.

Residuals, named rather than hidden. The keep set itself does not
grow, and that is the following slice. Live is still `active` or
`reloading`, so a direct-form unit that is inactive, activating,
deactivating or failed, an inactive restore oneshot that never moved
to link form because no reload was ever allowed, with no refresh
record, pin or link, can still be pruned, although discovery lists
unit files and knows it and transients already count `activating` and
`refreshing` as alive. The running process is not evidence either: a
unit whose main process still runs one snapshot after its definition
moved to another, which `services list` reads exactly, and a bridge
whose configured outbound helper sits in an old snapshot, are not kept
by those facts. A pin for a unit whose binary and home name no listed
snapshot is still not read, because it protects no listed snapshot.
Each keep-source change wants the guide, the CLI help and the
fake-manager tests, in held or touched files.

The lock serializes prune against refresh calls, not against a whole
turnover. Normal turnover builds its snapshot before any lock, takes
the lock per registry refresh, and moves the global binary after the
last one, so a prune that runs entirely in a gap, after the build and
before the first record, can still delete an unreferenced candidate
under `--keep 0` or an older explicit revision, and the inactive
apply does not recheck that its target exists. A turnover-wide lock,
or a target check under the refresh lock, lives in touched turnover
and refresh code. A build in hand is likewise only under its
per-snapshot lock, which prune does not take; a snapshot renamed into
place after prune listed is never a candidate, and one listed before
its builder dropped the lock is complete.

A dry run is unlocked and can be stale. Listing still drops a snapshot
whose `snapshot.json` cannot be read or parsed: that directory is
never deleted, which is safe, but it also does not count in the newest
`--keep`, and the newest kept are the newest overall, not the newest
otherwise-unreferenced its struct doc says. That wording, and possibly
behaviour, question is for the keep-set slice. Rollback records are
read unbounded and matched by substring, so a record mentioning a
commit in prose keeps it, and records are never pruned themselves. A
pin swapped for a pipe between the type check and the open can still
block the read, as can manual deletion under the lock; both are the
operator's own state root. Turnover's pin reader copy still reads an
unreadable pin as absent.

Evidence is recorded in the commit that closes this issue.
