---
title: 'eden-validate-remove: a current Eden validate slot refuses for its own daemon and its own mount'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-15T03:13:03+00:00
updated_at: 2026-12-15T05:46:16+00:00
closed_at: 2026-12-15T03:13:03+00:00
---

# Description

[spacecraft-preview] A completed Eden validate slot in the current
layout could not be removed through wrkslots. Two gates each refused
for the slot itself, not for a live run or another mount. The number
was verified free before the lane started (no 3076 file, commit or
reference stood in this tree or on current main, below the 3200 block;
assembly may renumber it and the version below beside parallel lanes).

First, validation-run liveness reported the slot's own active
`edenfs@` unit as a run that may still use the row, because the unit
names the slot. That exemption existed (#1204), but Python derived
the state directory only from a row path named `checkout`, the in-slot
layout it was written for. Since #1730 the slot is
`worktrees/validate/<slot>` and the mount is
`<eden_mount_root>/validate/<slot>`; neither is named `checkout`, so
no current daemon was ever exempt. Rust validation liveness had no
Eden daemon exemption in any layout.

Second, a shared Eden mount is an entry of its own `shared:<id>` peer
group (#1805). Removal unmounts that group only under managed roots,
and it passed only the worktrees and image roots. The current mount
is outside both by design, so the group refused for the mount itself
before `eden remove`, even with no other peer.

# Design

Only the exact slot is cleared, in both gates.

A row's paths already carry its slot directory first, then its
checkouts and any fences, and that order is now stated where the
paths are built. The own daemon is the `edenfs@` unit of
`<slot>/.eden-state`, for an all-Eden row only, with the existing
unit-name escaping. It is not derived from every path named for the
slot, so a daemon whose state stood under the external mount is a
different unit and still refuses. Another slot's daemon, an ordinary
run unit and the same unit beside a Git or mixed row still refuse.
Python judges the exemption per row, so one row's daemon naming
another row still refuses for that row; Rust judges one validate row
at a time and skips only that exact unit. A retained run handle bound
to the daemon unit is judged before the exemption in both editions,
exactly as before, so no recorded run is cleared by it.

The peer roots gain the exact derived slot mount,
`<eden_mount_root>/<slot-type>/<slot>`, beside the worktrees and
image roots. It is never the stored checkout path, which a corrupt
row could point elsewhere, and never the whole mount root: a sibling
slot's mount, a prefix sibling such as `<slot>-evil`, and a copy in
any other view still refuse by name with nothing unmounted. The mount
itself, a copy under it and a worktrees or image copy unmount deepest
first as before. The refusal now says `outside the managed roots`,
because the worktrees are no longer the only ones. Eden removal
itself stays with the Python edition (#2824); Rust still refuses it
by name and gains no unmount code.

Create rollback and abort-create run no peer unmount and are
unchanged, as are the process census, salvage, holds, owners and
every other removal gate. Wrkslots 0.12.3, the patch a fix earns, in
every copy.

# Acceptance Criteria

- A current-layout Eden validate row whose active own daemon names
  the slot and the external mount passes the user-systemd judgement,
  and the in-slot layout still passes.
- Another daemon, a mount-local state directory, an ordinary run
  unit, a Git row and one row's daemon naming another row each still
  refuse; Rust names only the exact slot daemon of an all-Eden row.
- A shared external mount, a copy under it and a worktrees copy
  unmount deepest first, and removal passes the exact slot mount and
  not the mount root.
- A peer at a sibling or prefix-sibling external mount, or outside
  the roots as before, refuses with nothing unmounted.

# Notes

[spacecraft-preview] Done in this commit, closing #3076
eden-validate-remove. The new Python tests were run first and failed
as reported (the own `edenfs@` unit named the validate row, and
removal passed no exact mount root), then pass with the peer
neighbours; the Rust helper test passes in the single crate. No live
slot, daemon or mount was touched, so a real current-layout removal
is unverified here. A real slot whose peer group also holds a copy
outside the worktrees, the exact mount and the image roots will still
refuse naming that copy, by the #1805 heuristic rule; that copy is
the operator's to unmount before a retry, and widening the roots to
guess at it is not this fix.

[spacecraft-preview] Follow-up, superseding the mount-itself part of
the design and acceptance above. The first real removal with that fix
passed both gates, then refused one step later: the peer order still
listed the shared mount itself, and a plain host `umount` of it met
EBUSY before `eden remove`, while the slot daemon was live. What
pinned it, and whether any deeper copy went first, was not measured.
The copies must still go before Eden, whose rmdir a remaining copy
pins (#1805), so the order is not reversed: it now lists every other
FUSE entry of the group and never an entry at the mount point,
stacked or not. `eden remove` is the one unmount of the mount, ahead
of the daemon stop and verification already in its sequence, and its
own failure still refuses. The exact slot mount stays a managed root
for copies beneath it; a sibling, prefix or outside copy still
refuses with nothing unmounted, and a mount with no copies is no peer
work. Eden removal stays Python-only (#2824), so Rust gains no
unmount code and its by-name refusal is the other edition's check.
Wrkslots 0.12.5 in every copy. No live slot was touched for this
follow-up, so the retry of that real removal is still its proof.
