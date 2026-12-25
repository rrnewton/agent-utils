---
title: 'wrkslots-share-transfer-sets: share-submodules counts tag objects and every ref, then transfers and reads back something narrower'
status: closed
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-25T11:28:47+00:00
updated_at: 2026-12-25T11:28:47+00:00
closed_at: 2026-12-25T11:28:47+00:00
---

# Description

[galaxy-preview] The first real `share-submodules --apply` refused before
converting anything, and the refusal was the command's own doing. Its fetch
had just written all thirty-eight migration refs into the primary, the
fourteen annotated tag objects included, and the readback then called those
same fourteen objects missing. Nothing was converted, prepared or deleted,
which is the safe direction to fail in, but no slot could dodge it: every
private clone of a repository with annotated tags carries tags its primary
already holds, so the first conversion couldn't happen at all.

Two mismatches made the three doors work from three different sets:

1. The inventory counted HEAD plus `for-each-ref --format=%(objectname)`
   over every ref, so an annotated tag contributed its tag object. It then
   judged reachability with `rev-list --all`, which lists commits alone.
   A tag object was therefore unreachable by construction, even when the
   primary held the same tag under the same name, and the conversion's
   readback asked the same question again and refused its own successful
   transfer.
2. The inventory counted every ref, while the transfer refspecs carried
   only heads, tags and HEAD. A private-only remote-tracking ref, stash or
   custom ref would have been counted and never transferred. That half
   hadn't bitten yet, since the clones in question tracked the same
   remotes as their primary, but a stash in a slot's submodule is an
   ordinary thing to have.

# Design

One map carries the whole conversion: HEAD and every ref under `refs/`, by
name and object, taken once by the inventory. Objects rather than commits
are the point, since an annotated tag contributes its tag object and a
custom ref can name a blob or a tree, so peeling anything would lose the
tip the shared store has to keep.

- Reachability walks `rev-list --objects --no-object-names --all`, which lists the tag
  objects, trees and blobs the primary's refs reach beside their commits.
  A walk Git can't finish answers nothing rather than a partial set, so a
  broken primary leaves every tip unreachable in the dry run instead of
  clearing the ones it happened to list first. The unreachable tips stay
  what they were, the counted objects the primary doesn't reach, and the
  report's fields don't move.
- The fetch carries the counted set whole, one wildcard for every ref with
  HEAD forced beside it. Only the unreachable tips need the bytes, but the
  migration refs are what keeps a private clone's tips reachable once its
  store goes, and a tip the primary reaches today through a branch of its
  own isn't promised that branch tomorrow. HEAD is forced because a
  refused earlier apply leaves its head ref standing.
- The readback asks the migration refs themselves for each counted pair
  exactly, rather than asking what the repository can reach. Those refs
  are the thing the conversion needs to keep. A ref the fetch couldn't
  carry refuses by name. A ref that moved or vanished between the
  inventory and the fetch refuses there too, unless stale residue
  masks the deletion, and the recount before deletion catches that.

Sound refs beyond the counted set don't refuse the repair. An earlier refused run
leaves its migration refs in this namespace, under the older
`heads/` and `tags/` spelling beside `head`, and demanding an empty
namespace would refuse the very slots the fix exists to convert. Each
counted pair has to stand, and residue that doesn't conflict stands
beside it.

Reflogs, pseudo-refs and dangling objects stay outside the set.
What conversion preserves is what HEAD and the refs name, and the guide
says so in those terms rather than letting a reader assume a stash's older
reflog entries come along.

Cold review found five ways that shape still wasn't whole, and the
successor takes all of them. Exact pairs don't prove the history below
them, since a keeper an earlier refused run left standing can be up to
date with a tree and blob missing below it, so one walk over every
counted destination has to finish and list every counted object before
anything is prepared. A private repository holding linked worktree
registrations blocks by name, because their HEADs and per-worktree refs
aren't counted and conversion would delete the store from under them.
Ref listings parse on Git's line feeds rather than Python's Unicode
lines, which had let a trailing U+2028 vanish from both readings, and
the reachability walk drops object names so a crafted path can't invent
an object. Every store is recounted immediately before any deletion,
linked registrations included, so a ref that appeared after the census
keeps the store that speaks for it. A stale keeper that a reshaped ref
would collide with moves to a fresh `residue-<n>/` name in either
directory/file direction, rather than going to a prune that would delete
other keepers. The keep name in the migration prefix flattens the
submodule, and a HEAD that moved since a refused run does overwrite
`head`, so residue isn't wholly untouched.

A second delta found the layout that still lost work. A nested
submodule with a sound standalone `.git` directory went with its
ancestor checkout before its own fetch ran, and the recount skipped a
store that wasn't a directory anymore, so a store inside its own
checkout or an ancestor conversion deletes now blocks by name and a
missing store refuses the recount. The keeper mover also deletes with
`--no-deref`, since a hand-made symbolic keeper otherwise took its
target branch with it. Two limits stay stated rather than hidden: the
closure walk proves nothing is missing without reading blob content,
so a truncated blob can pass it, and the recount protects changes up to
itself rather than across the deletion. Broken, invalid and dangling
keepers fail safely, although they can still make Git refuse.

The next delta widened both judges to the whole command. Ancestor
tracking couldn't see a store hosted in an earlier sibling, so the
inventory now checks every private store against every checkout
conversion deletes once they're all known. A symbolic ref standing
exactly at a counted destination also passed pairs and closure while
keeping nothing, so the mover treats it like a conflicting keeper and
the readback refuses a destination that's still symbolic.

The command is Python-primary, so there's no second edition to carry:
`validation/editions.json` records wrkslots' Rust mirror as absent, with
unported commands refusing by name, and the share-migration code exists
only in `py/wrkslots/cli.py`. The version copies still move together.

# Acceptance Criteria

- An annotated tag the primary already holds isn't unreachable in the dry
  run, and the slot converts over the migration refs a refused earlier
  run left standing, with that non-conflicting residue unchanged.
- A private-only annotated tag transfers and passes the readback, beside
  an annotated tag that names a blob rather than a commit.
- A private-only remote-tracking ref with a symbolic remote HEAD, a real
  stash and custom refs transfer in the same conversion as an ordinary
  private detached HEAD, the commit refs each reaching a commit nothing
  else reaches and one custom ref naming a blob.
- A ref the fetch can't carry refuses by name and object, with the private
  store and checkout untouched, so the readback is proven to stand between
  a counted tip and a deleted store.
- A broken object closure below an up-to-date keeper, a private linked
  worktree, interior and trailing U+2028 ref names beside a crafted
  object name, a ref created after the readback, and reshaped refs in
  both directory/file directions each have a named case.
- A nested standalone store, a store in an earlier sibling, a symbolic
  keeper whose target stands outside the migration namespace, and a
  symbolic counted destination whose target goes after the apply, and
  a chain of symbolic destinations each have a named case.
- The help, the guide and both changelogs carry the same terms, and the
  version checker names the bump.

# Notes

The cases above failed before their fixes for their own reasons rather
than on a missing symbol. On the original code the shared tag read as the
only unreachable tip, the private tags and the remote, stash and custom
refs each refused the apply, and the hidden ref refused with a bare
object name. On the first successor the broken closure and the linked
worktree both converted with the store deleted, the U+2028 names
mangled or vanished, a crafted path invented a reachable object, a late
ref went with its store, and the reshaped refs hit a refname conflict.
On the next successor the nested standalone store was deleted before
its refusal and the symbolic keeper took its target branch; on the
next, a sibling-hosted store and a symbolic counted destination each
lost their tip. The
ordinary dry-run and apply cases ride beside them.

This closes the code, not the live proof. A fresh `share-submodules
--apply` on a real slot still needs its own word once the fix has landed
and the dry run has been repeated, and the report on that apply should say
which pins and migration refs an earlier refused run had already written,
so nobody reads one command as having done everything.
