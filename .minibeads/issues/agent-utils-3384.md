---
title: 'shared-submodule-worktree-pin: a primary submodule update turns a clean shared slot into phantom mass deletions'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- wrkslots
created_at: 2026-12-23T07:34:14+00:00
updated_at: 2026-12-23T07:34:14+00:00
---

# Description

[galaxy-preview mu-condor] A clean shared-submodule slot starts
reporting every tracked file in the submodule as deleted, plus
`HEAD`, `config`, `objects/` and `worktrees/` as untracked, although
nobody touched the slot. Its files, HEAD and index haven't changed.
Git is comparing that sound index with the module git directory
itself, so the status is phantom, and the dangerous remedies are the
obvious ones: a reset or a commit in that state acts on Git's
internals rather than on the checkout.

Preparation is where the reasoning went wrong. Sharing moves
`core.worktree` out of the module repository's common config into the
main worktree's `config.worktree` and enables
`extensions.worktreeConfig`, after which create verifies a clean
slot. That absence isn't a state Git preserves. An ordinary
`git submodule update` in the primary, with or without `--init`,
writes the relative value back into the common config. The primary
still looks clean because its own value wins. A linked slot without a
value of its own resolves the shared one from its admin directory
under `.git/modules/<name>/worktrees/<id>`, which lands on the module
git directory, and every sibling slot breaks at the same moment.
Unsetting the common value only helps until the next primary update.

Probes on synthetic repositories ruled out the neighbours. Sparse
checkout inheritance stays clean in its old, cone and sparse-index
forms, the linked index is byte-identical across the breaking update,
identity can't flip a shared repository, and `git worktree add`
doesn't rewrite the shared value. Primary status, recursive fetch and
checkout, sync, init and absorbgitdirs don't trigger it either. A
post-provision hook that flips the extension by hand does reproduce
the phantom, which is the still-open create outcome in #2333
wrkslots-submodule-repo-create-flips-worktreeconfig.

# Design

Every linked worktree either edition adds pins `core.worktree` and
`core.bare=false` in its own `config.worktree`, but only where a
shared value could hurt it: the extension is on, the common config
holds `core.worktree` or `core.bare=true`, the repository is a module
git directory, or a pin already stands. Git reads the per-worktree
file after the common config, so later shared writes from either side
can't redirect the checkout. A plain repository with none of those
keeps exactly the configuration Git gave it. One whose common config
already holds `core.worktree` or `core.bare=true` does get a pin,
since the pin is correct if someone flips the extension later, and a
hook may be about to.

The pin reads the `.git` and `commondir` pointers directly, requires
the admin's `gitdir` link to point back at the same checkout, and
writes the file from outside any repository. Discovery can't be the
reader here, since the state being repaired is precisely one where
discovery resolves the wrong top level or fails on a shared value
naming a deleted path. Create pins before hooks run, and create
recovery pins an existing top checkout before sharing or hooks,
because nothing journals `worktree add` and its pin as one step and
verification can't stand in for it: the internal runner sets
`GIT_WORK_TREE`, so it sees a clean tree where plain Git resolves
the module directory. Shared-submodule creation pins what it adds,
recycle pins the top checkout and reruns the already-shared pass
before its hooks, and both Python fence repairs and the Rust
registration repair repoint the pin, because an absolute pin goes as
stale across a rename as the `gitdir` link did. Those paths only
reach a slot that's still clean, though.

A slot that's already phantom needs a command of its own, since
finish and recycle judge status first and see the phantom submodule
as dirty. `share-submodules --apply` is that repair. It recognises a
shared checkout through its pointers, nested ones and a common value
naming a deleted path included, and the pointers are the authority
rather than a fallback: Git discovery opens a copied checkout
happily through the sibling admin its `.git` file names, so a
linked-shaped checkout whose pointers don't agree -- a copy, a hand
move, an interrupted fence, a pruned or symlinked admin -- is blocked
by name in the inventory, the sharing pass and doctor alike, before
any populated gate can call a missing admin unpopulated, and every
pin's return is checked, because a checkout judged to need one must never
be reported repaired on a silent skip. The same guard keeps
identity, salvage, recycle admission, setup hooks and removal's
admin inventory out of a sibling's worktree. Pins stand before the
conversion preflight as well as the conversions, so one blocked or
dirty sibling doesn't keep a phantom component phantom. A crash
between a conversion's `worktree add` and its pin lands in the same
place, because the rerun now sees a shared checkout it pins instead
of skipping. The dry run names every pin it would write. It doesn't
write the primary's pin, a held slot, live use without
`--owner-consent` and an unverifiable top checkout still refuse up
front, and a blocked submodule still refuses the conversion, with
the sound pins standing.

Preparation and doctor had to move with it. A repository now counts as
prepared when the extension is on and the main pin names the source,
whatever unowned value Git left in the common config. Without that,
the first slot's ordinary hook made the second create refuse, since
Git copies a pinned slot's own path into the common config when that
slot runs an update. Doctor judges the pins themselves rather than
their presence, and it doesn't wait for the shared value to arrive.
A main pin naming a deleted path suppresses nothing, a correct path
with `core.bare=true` beside it isn't a pin, a clean older slot in
the just-prepared state is named before the next primary update
breaks it, and a pin a hand move staled is named even where no
common value stands. A missing pin is only a defect where a shared
value can reach it, which keeps an ordinary identity repository quiet. Doctor doesn't
invent a main worktree for a bare mirror either, since only its
linked pins exist to judge, while a distinct main checkout flipped
to `core.bare=true` still gets its pin judged, and a boolean Git
won't read -- in the common config or beside a correct pin -- is named rather than
treated as off or healthy. Its remedy names
`share-submodules --apply` for the slot, a hand pin for the main
worktree, a worktree outside a slot and a private clone, and says
not to just unset the common value or reset a phantom-looking
worktree.

`.gitmodules` is read from outside the repository as well, so a
boolean Git won't read doesn't hide the submodules below it. Both
editions also read `extensions.worktreeConfig` and `core.bare`
through Git's own boolean parser now. Comparing the text with `true`
missed `yes`, `on`, `1`, `TRUE` and a valueless key, so a
hand-enabled repository read as off.

Submodule sharing, nested repair and the worktree-config doctor
finding are Python-only today, and recycle already refuses
`share_submodules` in Rust by name, so there's no Rust sharing writer
to mirror. The parts Rust does have got the same treatment: its create
writer pins after `worktree add` and before hooks, and its
registration repair repoints the pin, which matters because a Rust
removal can fence a slot the Python edition pinned.

## What's still owed

- #2333 wrkslots-submodule-repo-create-flips-worktreeconfig stays
  open. The pin stands before hooks, so a hook's flip can't redirect
  the slot either edition delivered, and both editions have that case.
  Create still doesn't move the value into the main worktree or refuse
  the repository, though, so doctor can still name the main worktree
  as holding no pin of its own. Closing #2333 needs a decision on that
  remainder rather than a claim this change settled it.
- Existing slots don't heal on their own. Create deliberately
  doesn't mutate sibling slots' admin directories, adopt and
  import-existing don't pin what they register, and recovery, recycle
  and a fence repair only reach a slot that's still clean enough for
  those commands to run. An operator repairs a phantom slot with
  `share-submodules <slot> --apply`, one slot at a time, and pins a
  bad main worktree by hand. No live slot changes with this issue.
- A hand `git worktree move` leaves the pin stale, since Git knows
  nothing about it; doctor reports the mismatch even with no common
  value standing. A module repository under a differently named git
  directory still isn't detected by shape, although the extension and
  shared-value conditions catch most of those. Finish and recycle
  also still tell an operator to commit intended work when they meet
  a phantom submodule, so doctor and the guide have to be the place
  that names the real remedy.
- A foreign linked worktree still gets a true pin when the source is
  deinited or unpopulated, because that source can't prove which
  repository it owns and refusing could strand a genuinely shared
  slot whose source was deinited later. Where the source can prove
  itself, a foreign checkout is blocked or left alone by name.
- Nothing tells a lane that a shared submodule silently inherited the
  primary's sparse patterns, and Rust's create writer accepts
  `share_submodules: true` without sharing. Both predate this fix and
  neither changes here.

# Acceptance Criteria

- Two slots with nested shared submodules stay clean, with the right
  top level and doctor silent, after the primary runs a recursive
  submodule update twice. The cases assert clean
  `--porcelain=v1 -uall` status rather than config spelling.
- A hook that flips the extension in a submodule repository delivers a
  clean slot in both editions, a plain repository with nothing to
  fear keeps the configuration Git gave it, and `yes` enables the
  extension in both editions.
- Doctor names an unpinned slot before the primary update breaks it,
  a stale main pin, a bare pin and a hand move, while a soundly
  pinned repository stays silent. The real `share-submodules
  --apply` then repairs the phantom component and its nested leaf, a
  common value naming a deleted path, and a phantom top checkout,
  with each slot clean across another primary update.
- Create recovery pins the destination a crash left unpinned before
  the flipping hook runs, sparsity and its skip-worktree entries
  survive, and finish plus remove work after the primary reconnects.
- No live registry or module repository is read, and no live slot
  changes, for this change. The number and version survey read only
  issue filenames and version files in registered worktrees. The
  first real repair still owes the primary-update check above, since a repair checked only before that update hasn't
  met the cause.

# Notes

The number and version are surveyed rather than assumed. On
2026-12-23, 2,073 refs held issue files through #3381 apart from a
#9999 placeholder, dirty worktrees among 542 registered ones also
held #3380, #3382 and #3383, and #3384 appeared in no ref name,
commit body, issue history, worktree or recent scratch reservation.
Wrkslots takes 0.26.2 in position, one patch above the predecessor's
0.26.1. It was authored at 0.30.1, above the 0.29.2 at any ref tip and
the 0.30.0 an uncommitted worktree held, although main itself was at
0.26.1, so the assembler renumbered the pair together rather than
keeping a number nothing had claimed.
