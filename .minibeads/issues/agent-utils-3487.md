---
title: 'antlir-output-routing: the census prices a recorded redirection target and cleaning reaches its layer subvolumes, behind a dry run'
status: open
priority: 1
issue_type: feature
assignee: mu-condor
labels:
- wrkslots
- eden
- disk
created_at: 2026-12-28T16:42:00+00:00
updated_at: 2026-12-28T18:47:24+00:00
---

# Description

[galaxy-preview mu-condor] #3365 eden-precreated-redirections routes a layer
tool's output into the slot before the tool can claim host scratch, but nothing
counts or reclaims what lands there. On the build host every live redirection
of this kind still sits on the host pool at the root subvolume, while 51 of 55
buck-out mounts already sit on the scratch image, because #2973 and #3478 did
that work for buck-out alone. The census belongs in wrkslots, run by the
registry that owns the slots: this team's slots hold no Eden checkout at all,
so a host cleaner can only name another registry's mounts without bytes, and it
refuses anything at or under a fuse mount by design.

Layer output doesn't fit target routing in three places, and this design says
so rather than bending it. The destination isn't the central build cache,
since that root carries no per-slot quota and mirroring buck-out would move
layers between two unwatched places; the slot gives teardown custody and an
image ceiling, and the census reads the destination from the redirection
record so a later admission decision can move it. A layer is a btrfs subvolume
with its own qgroup, so the bound traversal buck-out cleanup uses refuses it as
a device crossing, and unlink and rmdir won't take it apart. No shim can guard
the build either, because the tool runs inside buck2 and adds the redirection
itself: precreating the redirection is the guard, and a census row is the check
that catches a misplaced tree.

# Design

Wrkslots stays generic. It prices every recorded redirection that isn't
buck-out, keyed by repo path, and the layer directory is the configured
instance rather than a name baked into the tool.

- Census first, and it ships alone. Audit carries the row in both editions,
  measured from the backing path the record names: a target at or under a
  known checkout refuses before any walk, binds are judged from the host
  mount table, host mount points inside a target are gaps, and the local
  walk's stale view, which can still gap or age ordinary files, stays a named
  residual. Ownership
  comes from a slot record plus `.eden-state/wrkslots-redirections.json` and
  the roots removal proves, while `derived_state` says separately whether
  the link or bind is still live, because a dead bind doesn't erase proven
  bytes. Inferred rows are visible mounts under a known checkout that no
  record claims. Unattributed rows claim only what the census searches,
  namely mounts below a checkout place under the Eden mount root and recorded
  or `*-target` directories inside unregistered slot directories; removed
  checkouts aren't included, and neither are host scratch for them, removed
  per-slot build caches, unmounted mount-root leftovers, fenced removal trees,
  orphan image subvolumes, or unrecorded targets in registered slots. The
  traversal stops at each subvolume root, prices ordinary files by allocated
  blocks, and gives each subvolume its own qgroup referenced and exclusive
  bytes, with no summed total beside them. Nothing in a row adds up to a
  chargeable total or a deletion return, since leaf exclusive bytes miss
  extents shared inside the target and allocated blocks ignore compression
  and reflinks, so a whole-target return needs set-aware accounting that this
  slice leaves owed. An unreadable tree or a missing qgroup read is a named
  gap, never a zero. Each row names its pool, its quota mode where sysfs says,
  its overlap and completeness, and the identity of the snapshot it came
  from.
- Routing is #3365, not new code. It replays over current main, gates, and only
  then takes the consumer configuration. The first real slot gets its redirect
  list read back and builds one layer, since no real build has exercised
  root-owned or read-only files at teardown yet.
- Cleaning gains recorded redirection targets beside cargo and buck-out, and
  the target directory keeps its inode for the redirection that names it. The
  command runs under the mutation locks, a hold protects the slot, and the gate
  scan's root list gains the redirection targets. An idle daemon holding the
  mount isn't a blocker, while a process working inside the target is, and
  unreadable processes get counted in the row. A predicted return needs
  set-aware accounting first, since per-subvolume exclusive bytes are evidence
  rather than a prediction and their sum misses extents shared inside the
  target. Immediately before deletion the command re-proves identity, the
  subvolume list with root ids, and that set-aware number; anything that moved
  refuses and asks for a fresh dry run. Subvolumes
  go through `btrfs subvolume delete`, deepest first and never a recursive
  delete, journalling intent first and reporting a partial deletion as partial.
  Inferred and unattributed targets are never cleaned here, because wrkslots
  can't prove they're regenerable output of a slot it owns. The census asks and
  a human answers.

Nothing bounds layer subvolumes per slot, and a hard ceiling still needs a
different substrate such as a per-slot image for the target. #3485
backed-production-admission gets no chargeable total from this census, and
whether admission charges a set-aware number at create belongs to the
reservation ledger, not to this issue.

# Acceptance Criteria

- Planted Eden audit rows in both editions cover a recorded target with ordinary
  files and nested subvolumes, an inferred tool-added mount, an unattributed
  target, an unreadable tree, and a failed qgroup read, with class, pool,
  ordinary allocated bytes beside each subvolume's own referenced and
  exclusive bytes, and no summed total, asserted and gaps named as gaps.
- Set-aware accounting prices a whole target as a set, ordinary files included
  in their own physical terms, before any dry run claims a predicted return.
  A dry run without it may list per-subvolume exclusive bytes as evidence, but
  it doesn't sum them into a prediction.
- A real dry run at the landed head, in the registry that owns Eden slots, lists
  exact paths, subvolume root ids, per-subvolume exclusive bytes beside the
  set-aware predicted return, holders, and gate state per slot, plus the rows
  it won't touch, and removes nothing.
- A human checks that list against a worded list slot by slot, since the gate
  scan can't see a plain buck2 build. One named dead slot then cleans with
  `--only`, the re-proof matches the dry run exactly, and the receipt records
  the set-aware predicted return beside the pool's free space and btrfs
  metadata before and after, with the target directory still present and its
  inode unchanged. If that number doesn't predict the return within metadata
  movement, cleaning stops until the accounting is right.
- A held slot, a running or queued gate, a live holder inside the target, and a
  target that changed since the dry run each refuse by name. No blanket `--yes`
  over Eden slots counts as acceptance.

The number is surveyed rather than assumed. One survey covered the whole design
block at main `d0b87b231764` — 2,379 refs, 663 registered worktrees, claims and
queues — and found #3478 through #3483 decisive in their own lanes and #3484
through #3487 clean, while the remote-placement owner confirmed it from an
independent scan of 2,180 refs. Main moves fast, so whoever files first
rechecks the block.

# Notes

The commit that carries this file ships the census slice alone, at wrkslots
0.32.0, and the issue stays open for routing, set-aware accounting, and
cleaning. Audit in both editions publishes `redirection_output` beside a
top-level `redirection_output_gap` for a slot box or an unreadable needed host
table: provable recorded targets priced by ordinary allocated blocks beside
each subvolume's own qgroup bytes and no summed total, inferred tool-added
mounts and the unattributed residue the census actually searches named by
path and pool with null bytes, and every unreadable tree or missing qgroup
read a named gap rather than a zero. Review settled the calls the design had
left too loose. The summed qgroup totals are gone rather than renamed, since
no sum of leaf qgroups is a number admission can charge; ownership follows
removal's roots with liveness separate; mounts come from the host table with
parent-aware visibility; and rows carry quota, overlap, completeness,
identity, `measured_at`, and stale-row revalidation against the original
snapshot. The entry and wall bounds divide in fair per-slot shares,
privileged reads and their cleanup included, records and scans and command output carry caps,
each pool's qgroup table is read once, and Python clips the wall to
`--scan-timeout` beside a metrics phase. A fixture can't plant a real bind
mount or subvolume without privilege, so inferred mounts and qgroups are
unit-tested in both editions against injected tables and readers, while the
CLI differential compares the recorded, mismatched, and stray rows exactly
apart from measurement times and allocated bytes.

What's still owed is exactly what the acceptance criteria name after the
fixtures: set-aware accounting for a whole-target return, the routing replay
and its first real layer build, a dry run in the registry that owns Eden
slots checked against a worded list, and one named dead slot cleaned with the
receipt. No live registry has run this census yet, and nothing here cleans
anything.

The number got rechecked at filing, as the claim asked. A fresh survey at main
`b012f360b47d` on 2026-12-28 covered 2,385 refs and 667 registered worktrees,
with #3484 through #3487 each decisive only in its own lane's claim and design
files, and no ref carrying an issue file for any of the four. This file is the
first of the block to be filed, so the other three still owe their own recheck.
The `depends_on` the draft carried for #3365 eden-precreated-redirections
didn't survive filing, because that issue isn't on main yet either; the text
above names the relationship, and the dependency can ride whichever commit
lands #3365 eden-precreated-redirections.
