---
title: 'dead-private-module: doctor and share-submodules call a slot healthy when Git cannot open its submodule'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-23T11:19:56+00:00
updated_at: 2026-12-23T11:19:56+00:00
---

# Description

[galaxy-preview] A slot whose submodule Git cannot open at all reads
as healthy to the commands an operator would trust to say so. The
submodule inventory lists nothing, both doctor walks stay quiet, and
`share-submodules --apply` exits 0 with `"applied": true` and empty
converted and pinned lists, although plain `git status` in the top
checkout exits 128. A successful repair of nothing is worse than a
refusal here, because it tells the operator the slot was checked.

Two shapes are proven, on synthetic repositories with a real gitlink,
a committed `.gitmodules` and the submodule's files still present. In
the first, the submodule's `.git` file names
`.git/modules/<name>` in the slot's own top checkout, and that module
repository has been deleted, so Git says the path is not a git
repository. In the second, the `.git` file is simply malformed, and
Git refuses it as an invalid gitfile format. The sharing pass does no
better with either one: it treats the path as unpopulated, tries to
add a worktree on top of the files that are already there, and
surfaces Git's raw refusal instead of naming the broken checkout.

The populated gate is where the judgement is missing.
`_submodule_worktree_populated` answers false when a `.git` file names
a git directory that does not exist, and false again when the file
does not parse, which is exactly the answer removal wants for a
fenced copy whose dead git directory carries no authored work to
inspect. The repair command and doctor need the opposite answer for a
live slot, but today they inherit removal's.

#3384 shared-submodule-worktree-pin doesn't close this, and it
doesn't claim to. Its pointer judge blocks a linked-shaped checkout
whose pointers don't agree, a pruned shared admin included, before
the populated gate can call it unpopulated. A dead private module
isn't linked-shaped, though: the path its `.git` file names doesn't
sit under a `worktrees` directory and holds no `commondir` or
`gitdir` link, because it doesn't exist at all, and a malformed
gitfile gives the judge nothing to parse. Both therefore come back
with no problem, correctly for a judge of linked worktrees, and then
vanish at the populated gate.

Nothing is quietly deleted in the meantime, which is why this is
worth its own issue rather than another round on #3384
shared-submodule-worktree-pin. Plain status in the top checkout
fails, and the internal status fallback re-raises a submodule it
can't read rather than omitting it, so finish and remove still meet
that refusal first. The harm is the false healthy verdict, and a
doctor that stays silent about a slot no one can work in.

# Design

The fix belongs to a general broken-checkout judgement, separate from
the linked-worktree pointer judge and separate from the populated
gate. For a declared submodule in a live slot, it distinguishes a
path that holds no checkout -- missing, empty, or deinited, with no
`.git` entry at all -- from a path whose `.git` entry is present but
unreadable. The first keeps sharing normally, as it does today. The
second is broken, and it's named by what was found: a gitfile that
doesn't parse, or the git directory it names that doesn't exist.

Widening `_submodule_worktree_populated` isn't the way to get there.
Removal, salvage and `initialized_submodules` legitimately treat a
fenced copy's dead git directory as no authored work to inspect, and
an unpopulated nested submodule has to stay removable. Those callers
keep the helper's current meaning, and the new judgement reaches only
the callers that report on a live slot.

Those callers then answer the way they already answer for a pruned
shared admin. The inventory lists the submodule as blocked, with the
detail, so a dry run shows it; the apply refuses by name and never
prints `"applied": true` for it, with any sound location pins written
first and standing, since one broken sibling shouldn't keep a
repairable component broken; and doctor names it exactly once across
its shared-submodule and worktree-config walks, rather than twice or
not at all. The sharing pass refuses by name before it tries to add a
worktree. No path deletes the submodule's files or clones over them:
the remedy tells the operator to preserve the checkout and restore or
rebuild the module repository by hand, because wrkslots can't know
whether those files are the only copy of someone's work.

Depth should follow the rules the blocked states already have. A dead
leaf under a sound component blocks the leaf while the component's
pin stands, and a dead component stops the inventory at the blocked
ancestor, as a mismatched one does. The audit also owes an answer for
the neighbouring `.git` shapes the probe didn't settle -- an
unreadable or non-UTF-8 gitfile, a symlinked `.git`, a gitfile naming
a file rather than a directory, and the same shapes at a slot's top
checkout -- saying for each whether the new judgement covers it or
another check already refuses it.

Submodule sharing stays with Python, as it was. Whether the Rust
edition's doctor carries either walk needs checking before anything
is mirrored there, and this issue shouldn't claim a Rust writer that
doesn't exist.

# Acceptance Criteria

- A real-command case drives both proven shapes, a deleted
  `.git/modules/<name>` and a malformed gitfile, each with a real
  gitlink and the submodule's files present. The dry run lists the
  submodule blocked with the reason, doctor names it once, and the
  apply refuses by name without ever printing `"applied": true`,
  while plain Git in the top checkout still exits 128 and the
  submodule's files are untouched.
- The controls don't move. Empty, missing and deinited submodule
  directories still share normally, a real private clone and a
  `--separate-git-dir` layout stay unblocked, and removal of a fenced
  copy with a dead git directory keeps working, since that is the
  shape the populated gate exists for.
- A dead leaf under a sound component blocks the leaf and leaves the
  component's pin standing, and finish and remove still refuse on
  status rather than treating the slot as clean.
- The neighbouring `.git` shapes named above each get a case or a
  stated reason another check already covers them, and the user guide
  and help say what doctor and `share-submodules` now do with a broken
  checkout.

# Notes

A review probe of #3384 shared-submodule-worktree-pin found this on
synthetic repositories; no live registry, module repository or slot
was touched, and no live slot is known to be in either state. The bug
predates that change, since main's inventory and doctor walks reach
the populated gate the same way, so this issue doesn't wait on it
except where the two changes touch the same walks.

This filing is the issue file alone. The guide section that describes
`share-submodules` is being rewritten by #3384
shared-submodule-worktree-pin, so a docs edit here would either
conflict with that rewrite or describe a judgement that hasn't been
built; the guide claim belongs with the fix.

The number is surveyed rather than assumed. On 2026-12-23, 2,099 refs
held issue files through #3385, apart from a #9999 placeholder, and
one worktree among 557 registered ones also held #3385, with #3380
held only by an uncommitted worktree. #3386 appeared in no ref name,
commit body, issue history, worktree or recent scratch reservation.
