---
title: 'eden-salvage-working-copy-parent: salvage judges the working copy, not the revision Eden last checked out'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- wrkslots
- eden
created_at: 2026-12-23T04:02:45+00:00
updated_at: 2026-12-28T22:47:58+00:00
---

# Description

[galaxy-preview mu-condor] A cleanup pass over real Eden slots found
dead-owner salvage refusing every slot that had committed anything.
`eden.parse_info` filled `CheckoutInfo.revision` from
`checked_out_revision` alone, and enumeration then compared
Sapling's `.` with it, although the daemon can leave that field at
the base it checked out while `working_copy_parent` follows the
working copy. The refusal therefore fired by construction rather
than on anything an operator did, and several slots with accounted
drafts couldn't be removed at all.

The finish path had the quieter half of the same bug. It recorded
the checked-out revision as the checkout head, so a clean committed
slot archived the base it had already left, and a validate checkout
that committed after its journal write looked unmoved to the pin
that exists to catch exactly that.

The fake daemon hid all of it. The salvage fixture answered
`checked_out_revision` from `sl log -r .`, so the two revisions
could never differ in a test, however the real daemon behaved.

Fixing that comparison alone still wouldn't free an ordinary slot,
which the rebased fixture showed straight away. Amending or rebasing
leaves extras in a commit, its hash covers them, and
`sl export --git` carries only the branch among them, so verification
called a sound archive damaged when `import --exact` couldn't
reproduce the node. A review had already named that residual for an
amended ledger draft and left it uncharged, and a stack nobody ever
rewrote is the unusual case rather than the normal one.

# Design

`parse_info` carries both revisions and validates both as nodes.
An absent parent is an older daemon, and the checked-out revision
is all it can offer, while a parent that's present but null or not
a node refuses instead of falling back to a revision that may lag
the working copy. `current_revision` names the result, and salvage,
the clean proof and creation all judge or record that one. They
normally agree at provisioning, so creation's change pins the
invariant rather than a shape anyone has seen.

Eden salvage, finish and creation stay with the Python edition, and
Rust refuses an Eden removal by name. A rename's clean proof is
Rust's only `eden info` reader, so that parser now matches Python's
field and node validation for every answer a daemon can give;
otherwise a rename would succeed in one edition over a daemon answer the other refuses. Rust finish
still judges an Eden checkout with Git, which is a parity gap that
predates this issue and isn't closed here.

The current stack position keeps deciding what's owned, because the
ledger capture reads `draft() & ::.` and this change doesn't touch
attribution. A working copy in the middle of a rebased stack
salvages the drafts under it, and a rebased tip above it that no
capture saw takes custody and stays in the backing. A clean move to
a newer public revision archives a receipt whose source isn't the
recorded head, so it isn't hollow, and it pays for no export,
bundle or clone.

Verification reads each draft's extras from the bundle it just
unbundled, which holds the lossless commits, and it marks a draft
holding anything beyond the branch as bundle-only beside its patch.
Reading the bundle rather than recording a flag matters twice: an
archive whose checkout is gone answers the same way, and no receipt
field changes, so an older reader sees the shape it always saw. The
clone then runs only where an importable patch or a working-copy
patch needs one. A patch that doesn't reproduce a node for any other
reason still fails by name, since the extras are proved from the
commit rather than guessed from Sapling's error text.

# Acceptance Criteria

- Real Sapling fixtures cover a draft on a public base with a dirty
  tracked file, whose parent bytes come from the draft, a clean move
  to a newer public revision, a rebased stack judged mid-stack, and
  the ordinary composition those three miss: a rewritten draft with
  a fresh child and dirt, where the clone runs, the child still
  imports exactly, and the rewritten draft reads bundle-only. The
  validate journal pin's fake moves the working copy while the
  checked-out revision stays at the base, since that's the shape a
  real daemon takes.
- An older daemon without the parent still salvages uncommitted work
  and refuses a committed slot, since it can't prove `.`. A daemon
  naming another node refuses the same way and keeps everything.
- Both editions accept and refuse the same `eden info` answers, and
  the fake daemons leave the checked-out revision at the base.
- No live slot changes with this issue. The first real removal after
  it lands still owes its receipt a read-back, since no patched
  salvage has run against a real daemon or a lazy checkout.

Two findings from the same cleanup pass aren't this fix. The
120-second Sapling calls are #3373 eden-salvage-call-bounds, and
they need measuring again first, because that pass ran code from
before #3187 wrkslots-eden-remove-aggregate-timeout narrowed the
census to the ledger. The present-but-empty agent row and the row
whose recorded local remote it was are #3374
wrkslots-empty-agent-row-recovery.

The number is surveyed rather than assumed: 2,023 refs held issue
files through #3371 apart from a #9999 placeholder, no commit body
cited #3372 through #3374, and none of 517 worktrees held those
files. Wrkslots takes 0.28.3 in position. The fix was authored at
0.29.2, above other wrkslots work that didn't land in that order, so
the assembler renumbered it when the fix moved over current main;
#3372 through #3374 were still free on main at that point, with no
issue file or citation holding any of them.
