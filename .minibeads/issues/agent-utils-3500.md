---
title: 'eden-salvage-narrow-verification: Eden salvage proves the slot''s work without moving the public ancestry'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- wrkslots
- eden
created_at: 2026-12-29T05:51:15+00:00
updated_at: 2026-12-29T12:23:00+00:00
---

# Description

[galaxy-preview mu-condor] Fifteen finished Eden slots each spent their whole
900-second pre-destructive pool on one `sl bundle` call, and none of them
removed. This is the removal #3373 eden-salvage-call-bounds said the narrowing
should be filed against, so this issue is its successor rather than a reopen:
the call-class caps #3373 designed landed with #3494
eden-mount-removal-defects, while narrowing what the seed bundle and the
verification clone transfer stayed a named residual. The refusal couldn't even
say which bundle had timed out, because it named six arguments and the drafts
bundle and the seed read identically that way, which is also #3373's first
criterion still unmet.

The staging directories settled it. Each sampled slot held a complete drafts
bundle and a receipt in pending verification, and the one node its refusal
named was the receipt's sole public base. Those bases sat tens of millions of
revisions deep, while the slots held one to three drafts in bundles of one to
eight megabytes, written seconds after their patches. The seed asked for the
base and its whole ancestry, treegroup and file groups beside the changelog,
with on-demand lazy fetches still allowed. No pool number fixes a call shaped
like that, and the aggregate pools and the no-flag rule stay exactly as they
are.

Pricing the routes behind the seed mattered just as much, because no real slot
had reached them. A local clone of the mount copied gigabytes of lazy store
and aborted, since its default path is the local mount while its graph wants a
remote peer. A full `goto` in a working clone hit Sapling's agent tree limit
after fetching gigabytes and materializing nothing. A lazy no-update clone of
the upstream took well under two seconds and megabytes, the draft was absent
from it, and unbundling the staging bundle put exactly that draft back as a
draft. `import --exact --bypass` reproduced a control patch in half a second
and refused the same patch damaged, so nothing in the proof needs a checkout.

# Design

The bundle proves itself from its own bytes, as far as its bytes go. Every
commit, flat manifest, file and tree revision it carries is reconstructed and
hashed to its node; its changed-path trees and files, its merge roots and
every entry the carried parents let the reader compare have to stand in it;
its commit set has to be exactly the recorded bundle nodes, and each draft's
parents have to be the recorded ones. Two reviews priced the middle claim
before it held: a bundle reframed with its file groups cut away read cleanly,
unbundled cleanly and stood as drafts while its files aborted, and then a
merge with one public parent fell between the changed paths, which it doesn't
name, and the parent comparison, which has no manifest here to compare
against, so a merge-only bundle with its treegroup dropped verified with no
trees at all. A merge's root therefore has to stand in the bundle outright,
while an empty single-parent commit doesn't need one. A subtree below that
root stays a named limit where a parent stands with the bases, because an
absent one reads the same whether it's the parent's own or a new combination
of both parents' changes in one directory. A mode change against a public
base writes no file revision and leaves the same bytes as a hollow bundle, so
the draft's patch, or a scoped diff in the source for an ancestor with no
patch, places exactly those paths and anything else fails by name. That
evidence is about content and mode rather than the file node -- a forced copy
of an identical file beside a chmod writes a revision carrying copy metadata
and still answers with three mode lines -- and a quoted mode section in a
commit message can't place a rename, because a later section whose
destination is the path refuses the patch as evidence. Extras come from the
commit text, so an amended draft still reads bundle-only when its checkout is
gone. Sapling's own bundle listing wasn't enough either: it doesn't hash
commit text, and a flipped content byte listed cleanly in the probe. Phase is
another thing the bytes don't carry, since Sapling writes no phase part into
these bundles, so the recorded phase is judged as recorded and a lazy
scratch confirms it where one
stands. The receipt names the prerequisite plainly: restoring the bundle needs
a repository holding the bases, because the archive is drafts against held
bases and self-contained public ancestry bought protection against nothing a
public node needs. An older reader ignores the new receipt fields and verifies
as it always did, seed and all.

Patches prove in a store-isolated scratch without a working copy. Where the
backing names a remote upstream, the scratch clones that upstream lazily,
unbundles the drafts into it, and reads its draft set with auto-pull off, since
a bare hash lookup would otherwise fetch the draft the archive is supposed to
carry. A backing with no remote keeps the local clone whose sharing is proven
off. Draft patches import with `--exact --bypass`; the working-copy patch rides
a synthesized header at the source revision, and scoped reads compare the
commit Sapling made, executable bits and removals included. Custody-only,
untracked-only, merge-only and extras-only archives don't pay for a scratch at
all. A base a selective clone doesn't hold is pulled by name before the unbundle,
since no clone contract promises every maximal public ancestor and pull had
left the call sets with the seed. A scoped files read is judged on its stderr
beside its code, because a removal's expected answer is an absence and a
tree fetch that never landed leaves one too, beside the one warning Sapling
prints for a requested name that itself looks like a glob. A draft whose
patch carries a diff trailer reads bundle-only by name,
because the bundle carries the exact commit; the guard fires before Sapling
judges the patch, so that draft never gets an import check and the receipt
doesn't claim it did.

Refusals name their call. A timed-out data call says whether it's the drafts
bundle, the verification clone, the unbundle, a patch import or the scratch
reset, with the owned draft and bundle-node counts, the bases, the sizes
involved and the host load beside it.

# Acceptance Criteria

- A fixture whose base has real ancestry with nested trees asserts what
  verification transfers: one drafts bundle against the base, no seed, no init
  scratch, no pull or goto, every import bypassing the working copy, and no
  `all()` reading of a graph.
- The bundle reader hashes bundles Sapling itself writes -- a modified file, a
  nested binary, an amended draft, a merge and an empty commit, in the
  compressions Sapling names -- and refuses flipped content, truncation,
  padding, a bundle with its file groups cut away, a public-parent merge
  with its root segment dropped, a merge-only bundle with no treegroup, and a
  removal-only copy whose files read didn't answer. A mode-only draft
  verifies on evidence outside the bytes, a synthetic flat manifest and
  carried delta cover what Sapling wouldn't write here, and Sapling's own
  listing is the independent reading of the commit set.
- A lazy-upstream fixture unbundles and imports without a checkout, an archive
  whose checkout is gone still proves its bundle, and the existing merge,
  rewritten-draft, working-copy, custody and isolation cases keep their proof
  levels.
- The bundle reader reads changegroup 03 in the retained shapes -- bzip2, a
  treegroup, empty manifest and directory sections, a chain that revises one
  file in every commit -- with Sapling unbundling the fixture as the
  independent reading, and damaged, flagged and unknown versions still
  refuse by name.
- Refusal naming is pinned with injected clocks, the guide's bound list moves
  with the call sets, and there's still no flag.
- One finished real slot salvages and verifies in minutes on a loaded host,
  agreed with the team that owns it, with its receipt read back and the elapsed
  split reported per stage. The removal itself runs only if that team asks.

# Notes

## The first live proof, and changegroup 03

The owning team chose a suitable finished slot, and the proof stopped safely
before any removal: the reader took changegroup version 02 only, while that
slot's bundle and all 25 retained bundles beside it were version 03. Sapling
on a gate host writes 02 whatever the changegroup3, treemanifest and
large-file configuration says, which is why every fixture missed it. The
retained bundles were read back without touching a live slot. All 25 sit
under bzip2 with a treegroup, one to three commits down to a public base, an
empty manifest group and the empty chunk after it, one to 67 file groups,
five to 95 trees, no merge and no storage flags, and their 699 revisions are
each a delta against nothing that hashes to its node.

Version 03 adds two flag bytes to each revision header and that empty chunk
between the manifests and the files, so the reader takes both in every
section and keeps the refusals it already made. A revision whose flags say
its text is censored, an ellipsis or a pointer to content stored elsewhere
refuses with its flags, because hashing a pointer doesn't prove the file.
Directory manifests inside the changegroup, the treemanifest parameter and an
unknown version refuse by name too. The fixtures keep the retained joints at
a size a gate can afford and copy no retained bundle in: Sapling writes the
bundles, only the version's framing moves, and Sapling unbundles the result
and reads a file out of it. A flat manifest at 03 rides beside them, since
that's the one section every retained bundle had empty.

## What slot proves the import

A slot without a diff trailer isn't quite enough on its own, because the
trailer is only one of the ways a draft reads bundle-only. The import proof
needs at least one salvaged draft row -- a ledger draft, not an intermediate
ancestor the bundle happened to carry -- that a patch can reproduce exactly:
one parent, no commit extras beyond a branch, no diff-trailer line in its
exported patch, and a parent the scratch holds. Extras are the condition an
ordinary stack fails, since amending and rebasing both leave some; of the 39
commits in the retained bundles, 38 carry mutation extras, so a clean,
never-amended draft on a public base is the shape to ask for. A clean working
copy keeps the reading simple, though it isn't required, and where the
backing names a remote upstream that one slot also proves the lazy clone, the
unbundle and the drafts reading back as drafts. A trailer draft still proves
the bundle and the unbundle; what it can't prove is `import --exact`, because
the guard fires before Sapling judges the patch and the receipt says
bundle-only by name.

This issue stays open until that real slot happens. The fixtures prove the
calls move the slot's work, and the route prices came from a real backing, but
neither is a removal.
