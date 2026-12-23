---
title: 'eden-bare-backing: a bare backing name works without a worktrees image'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- wrkslots
- eden
created_at: 2026-12-23T07:21:34+00:00
updated_at: 2026-12-23T07:21:34+00:00
---

# Description

[galaxy-preview mu-condor] `create --eden main=source-repo` only meant
something where a worktrees image configured that name. Everywhere
else the resolver returned the bare word untouched, so the create
wrote its journal, made the slot directory, and handed a relative
path to `eden clone`, which judged it under whatever working
directory the caller happened to stand in. Usually that failed with
a clone error that named no route forward. Worse, a directory of
that name under the working directory would have answered for it,
so the same command could quietly clone different repositories from
different shells. The host that showed this had no worktrees image
in force at all, while its existing Eden slots already recorded the
working local backing by absolute path, so everything needed to
answer was sitting in the registry and nothing read it.

## What this change does

A bare name now resolves from the Eden slots this machine records,
and it never reaches `eden clone` unresolved. An active row that
cloned from a local backing names it as a canonical absolute path, and
the name matches either that path's last component or the
repository its upstream names, which matters because a shared store
often lives under a directory name of its own. Aliases of one
directory count once, the directory must still be there, and no
daemon is asked, so held rows and rows a reboot left unmounted
teach the name exactly as live ones do. The create also passes the
plan its journal names into provisioning, rather than resolving the
assignment a second time against rows or a filesystem that may have
moved.

Nothing looser gets guessed. The first slot on a machine still
takes `--eden main=/absolute/path/to/source-repo`, and the refusal
says exactly that, with the caller's own checkout name in it. A
recorded backing that's gone and several distinct backings for one
name each refuse the same way, a gone namesake beside a present one
included, listing what the records hold, and
all three refuse before the journal, the slot directory or any
daemon call. Where an image is in force but names no backing, the
refusal also names `eden_backing_repo` and the seed verb; a host the
image doesn't include isn't told to build one to clone a backing it
already has. Archived rows don't count, and neither do rows that
cloned from a URL or an older create recorded from a relative
spelling, because none of them proves a local path this machine
can clone from now. The upstream is read the way Sapling reads it,
last local default wins and an unset really unsets, which also
stops a lazy seed cloning a stale upstream. A `%include` after
that default could retarget the store from a file this parser
doesn't resolve, so identity treats the upstream as unknown there
and the store teaches only its directory name; seed reports keep
the local value, since an unrelated include is common. The seed
route in a refusal appears only for a name the image would accept.

There's deliberately no new configuration key. An absolute path is
host-local, so a key would belong in the untracked host override,
with a reader floor and parity in both editions, and it would ask
every operator to write down a path their slot records already
hold. Records need no schema change either, since the resolved path
is recorded exactly as an absolute create always recorded it, which
keeps older readers whole.

Configured in-image backings still win outright. A recorded local
backing doesn't widen what an image allows, an unconfigured name
still refuses against the configured entries, and paths and URLs
keep standing as spelled everywhere no image rules them out.

## Evidence and what's owed

The tests are hermetic, with the stub daemon, and they cover both
worlds. Without an image, a first create by absolute path and a
second by bare name clone the same backing and record it twice,
while an unknown name beside a decoy directory under the working
directory refuses with no journal, slot or clone call. Unit cases
cover the upstream name, other machines, ambiguity, a gone record,
aliases, relative rows and path-like spellings. With an image, one
case resolves a recorded local backing where the image names none,
and another proves the seeded in-image backing wins over a recorded
local one while a recorded name the image doesn't configure still
refuses.

Breaking, as a minor below 1.0: a bare name that used to clone a
directory under the working directory now refuses unless a slot
records it, and the refusal names the absolute spelling. No live
slot was touched and no real daemon ran, so the issue stays open
until a create on a host without an image in force clones by bare
name and someone reads the row back.
