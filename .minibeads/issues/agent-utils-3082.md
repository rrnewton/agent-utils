---
title: 'abort-empty-mount: an empty image subvolume wedges recover --abort-create'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-15T09:14:15+00:00
updated_at: 2026-12-15T09:14:15+00:00
closed_at: 2026-12-15T09:14:15+00:00
---

# Description

[spacecraft-preview] A flat create stopped after its worktrees-image
storage was made and before `git worktree add` left a CREATE journal
recording `created: []`, no ACTIVE row, and an empty btrfs mount at
the slot. `recover --abort-create` exited 3: abort preflight saw
that the destination existed and asked Git to verify a checkout
there, so `git rev-parse --show-toplevel` answered that it was not a
Git repository. Plain resume takes the same probe. Quarantine is
not the remedy: it needs both owners dead and a journal at least
24 hours old, and it leaves every artifact in place.

The number was verified free below the 3200 block in this tree;
assembly may renumber it and the version below beside parallel
lanes.

## Fix

Delivered in wrkslots 0.13.1. Only one shape is new: the one
checkout of a flat create, nothing recorded created, standing as an
empty directory at the slot itself. It is judged absent only when
the storage is proven to be that create's own. The bind layout
requires exactly one btrfs mount at the slot, on the configured
project image (top mount, loop backing and visibility checked) at
this slot's subvolume, with no conflicting bind record; the direct
layout requires a subvolume root reached through that image or its
validate bind. Emptiness is read through the descriptor whose mount
id was checked. Git must register no worktree there, and the branch
must be absent or still at its recorded start.

A proven bind from the mount-then-record crash window is recorded
before the ordinary use census, so the census owns the mount and
ordinary removal unmounts it, checks underneath, drops the record
and deletes the subvolume. The storage is proved again after the
census and before removal, so late content is preserved. A foreign
or stacked mount, another project's image, a per-slot image,
content, a registration or a moved branch refuses by name with a
remedy, and the journal and storage stay. Nested slots, recorded
checkouts and every nonempty path keep the ordinary Git preflight.
Classification still calls the path unrecorded; recovery is the
command that resolves it. Create recovery stays Python-only: Rust
`recover_main_write` still refuses resuming a create journal, so no
Rust recovery code changes.

The live recovery, once this version is the one running, is the
command that refused, with the live coordinator named:

```bash
wrkslots --project-root PROJECT recover --slot SLOT --abort-create \
  --coordinator-pid COORDINATOR_PID --coordinator-authorized
```

No hand unmount, journal deletion, quarantine or plain resume.

## Tests

Focused tests only, a real journal stopped at `git worktree add`
with the mount table and privileged image commands faked on real
directories: the recorded bind failed first with the reported exit
3 and `git rev-parse` refusal, then recorded, unrecorded-with-branch
and direct storage cleaned, and foreign, stacked, registered,
moved-branch and late-content states refused intact. No Cargo or broad
gate in this slice, and no live slot, journal, registry or mount was
touched, so the live retry is still its proof.
