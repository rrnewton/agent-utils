---
title: 'dead-private-module: doctor and share-submodules call a slot healthy when Git cannot open its submodule'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-23T11:19:56+00:00
updated_at: 2026-12-23T16:49:47+00:00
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
the callers that report on a live slot. One monotone widening did
prove necessary in review, and the notes below record it: the gate
takes the strict parse or the legacy stripping read, which adds only
sound spaced layouts and takes nothing away.

Those callers then answer the way they already answer for a pruned
shared admin. The inventory lists the submodule as blocked, with the
detail, so a dry run shows it; the apply refuses by name and never
prints `"applied": true` for it, with any sound location pins written
first and standing, since one broken sibling shouldn't keep a
repairable component broken; and doctor's worktree-config check
names a broken slot checkout while its shared walk stands aside for
it, although a dead source earns the preparation row beside that
finding, because the worktree-config walk dedups the source across
every slot in the run and a submodule only the slot's branch declares
is reachable from the slot side alone. The sharing pass refuses by
name before it tries to add a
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
  submodule blocked with the reason, doctor's worktree-config check
  names the slot checkout with no shared-submodule row beside it, and the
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

The fix stacks on #3384 shared-submodule-worktree-pin rather than on
main, although the bug predates it. That change built the seam this
one needs -- the judging gate, the pointer judge and the
top-checkout report don't exist on main -- so a main-based cut would
have reinvented all three and then conflicted in every one of them.
Probes on the stacked tree widened the design in one place. An empty
`.git` directory isn't in the neighbouring list above, but discovery
walks past it to the slot's own repository, so the inventory called
the submodule a private clone whose private repository was the
slot's `.git` itself, and a sound symlinked `.git` aliased the
source the same way, with the source's bytes listed as reclaimable.
The judge therefore carries a structural git-directory test beside
the lexical one, and the private-history scan and the source proof
ask it too, since neither shape makes Git refuse.

Review widened the parse in two places the first cut missed, and
both are in. The admin's `commondir` and `gitdir` links were still
read with a strip, so a trailing space in `commondir` left a
prepared, pinned shared submodule reading as shared while Git
exited 128 in it and in the top checkout, and a NUL in either link
crashed the inventory and the pin enumeration; the fence repairs
read `commondir` the same way, so they take the shared core too.
The backlink's claim stays precise, since Git's status doesn't
consult it and what a bad one breaks is the registration. The
populated gate also still stripped, which meant a trailing-space
module directory Git creates itself parsed and then vanished, so
the gate takes the strict parse or the legacy read and discovery,
the config reader and the pin judge keep the space Git printed.

A second review round found the fence repair still stripping its
own `.git` file, thirty lines above the `commondir` the shared core
had just fixed, and that's the serious half of this change. On
layouts Git itself creates, a lone trailing-space private submodule
couldn't get through a fence rename at all, and where the stripped
neighbour also stood the repair resolved the neighbour, wrote this
checkout into that repository's `core.worktree` and reported
success, since its closing check asks Git for this checkout's root
and its own repository was never touched. Both repairs now read the
gitfile through the shared core behind their bounded read, so an
invalid or NUL gitfile refuses by name and CRLF, blank lines after
and a lone CR repair the way they link; the matrix asserts the
both-neighbours shape by every module config's bytes, because
whether a repair refuses can't tell a correct repair from a write
into the neighbour. Discovery had the matching hole one character
class over, since `splitlines` also splits on a vertical tab, a
form feed, the file, group and record separators, NEL and U+2028
and U+2029: it splits on LF alone now, which also gives identity
back the vertical-tab submodule the stripping reads had set before
they moved onto that helper.

A third round showed that discovery answering None for a CR wasn't
enough to make its callers block by name, because no walk reached
it. Every walk finds its submodules in a `-z` config listing first,
and a text read had already turned a CR into an LF there, so the
key truncated at the CR, the option never read as `path`, and a
submodule Git itself created -- `submodule add` accepts a CR in a
name or a path, where it refuses an LF in a key outright -- wasn't
in the inventory, earned no doctor finding and wasn't visited by
the fence repair. The four `.gitmodules` copies (the declared list,
identity's own listing, one commit's blob and the
declared-initialized enumeration behind its raw subprocess) now
read bytes through one shared parser, with surrogateescape so a
name that isn't UTF-8 round-trips instead of crashing that last
reader. The worktree-config reader takes the same parser, because
it's the same listing shape and leaving it as text would have kept
preparation refusing a plain-named CR checkout by the LF directory
nobody printed; doctor's memo moved with the listings, and its cost
cases count both runners now. An LF inside a name stays ambiguous
in a two-line protocol with no `-z`, and a CR fares no better in
discovery itself, but the walks reach the judges now, so the CR
shapes block by name and the plain-named CR path reads as the
private clone it is. The same round took the directory half of the
fence repair one step further: an empty or valueless
`core.worktree` still read as no pin, since the condition asked for
a non-empty string beside the exit code, and Git exits 128 in
either shape. The exit code alone answers now.

A fourth round caught what reading that plain-named CR checkout
correctly had also done: it made it look shareable. On an ordinary
create, an unpopulated slot beside a populated source, the sharing
pass prepared the primary repository, added a linked worktree Git was
perfectly happy with, and only then found that the strict parse won't
accept the backlink Git wrote, because that backlink carries the CR
in the checkout's own path. The rollback didn't know the worktree
existed, so it restored the common config around a registration it
left standing and every retry refused the checkout as blocked, where
the predecessor had left the identical layout to a stock private
clone that worked. The apply reached the same wall by the destructive
road, since the inventory listed the populated clone as private and
reclaimable: it transferred the tips, prepared the source, deleted
the slot checkout, added the linked worktree and refused at the pin.

Sharing declines those checkouts now, and it decides before the
fetch, the preparation and the add. The judge covers both absolute
paths Git writes, the checkout's `.git` in the admin's `gitdir` link
and the admin below the module repository in the gitfile, and it
covers the class rather than the character the review met: a CR, an
LF, which stranded the same way before this change, and a non-UTF-8
byte in either path, since the pointer readers decode UTF-8 by hand.
It resolves the checkout first, because Git resolves the destination
before it writes the backlink, so a plain link into a CR tree is
declined and a CR link into a plain tree still shares. A tab or a
vertical tab isn't in the class and still shares. The inventory
blocks the private clone with no reclaimable bytes and the apply
judges it again in its own preflight, before anything is transferred
or deleted; doctor's shared walk says nothing, because a checkout
sharing would decline isn't shareable-but-unshared, although an
unexpected source keeps the row that's about the repository. The
lock-free prefetch and recycle admission decline with the pass, so a
pinned commit the shared store won't need can't refuse a create or a
recycle the stock clone would serve. Prefetch knows only the relative
path and the common directory, which is enough for the declaration
itself and everything below it; the locked pass judges the resolved
checkout exactly.

Blocked has to mean the slot there, not merely a skipped entry.
Converting a private ancestor deletes the whole tree below it and
then its store, so skipping a CR leaf while converting its component
would lose the leaf the skip was meant to preserve, which is the same
reason a broken or dirty sibling already refuses the conversion after
the pins stand. On the create road the decline stays per submodule,
so a plain sibling and a plain component still share.

The insurance for a pin refusal nobody predicted is in as well. The
worktree is recorded where it starts existing rather than where the
pin returns, the snapshot stands even where preparation changed
nothing, and the attempt takes its own worktree back out when the pin
won't stand, since recycle shares without snapshots and would have
had nobody to leave it to. A removal that fails keeps the entry
recorded, so the rollback still tries and still says what it left.
Keeping the snapshot does move one later-failure spelling: a create
whose hook fails after sharing from an already-prepared source now
rolls the added submodule worktree back and resets the hook progress,
where it used to leave the worktree standing, and recovery re-adds it
and reruns the hooks. That's the rollback's existing contract for an
unprepared source, and I'd rather a reviewer attacked it than found
it.

Removal's answer for a CR declaration is deliberate rather than
accidental, and the matrix pins it. The populated gate still
answers unpopulated for a gitfile carrying an embedded CR, under
the strict parse and the legacy read alike, exactly as it did while
the declaration was invisible, so `initialized_submodules` and the
unpushed checks over it don't move. What moves is the
declared-initialized enumeration, which sees the checkout now, so
an abort preserves it for inspection instead of deleting it unseen.

The remainders stay disclosed rather than absorbed. The
unit-proof teardown classifier still refuses a spaced private
submodule by name as unclassifiable, which is wrong but fails closed
and predates this change. Printed-path and index readers outside
the config listings are still text, some of them on `splitlines`,
so a vertical tab in a top checkout can refuse there, a fence
repair's closing root check refuses a checkout whose own path
carries a CR rather than repairing it, and the indexed-gitlink
listing still looks for that path at its LF spelling, so
`initialized_submodules` omits the populated clone and the
recursive-init guard beside it answers nothing for a
registered-but-empty CR path where the plain control names the
submodule, while a populated one now passes that guard where it used
to refuse; those readers refuse or omit the path where the config
walks above now name it. The bytes parser's claim is the `.gitmodules`
and worktree-config `-z --list` listings, too; the configuration
digest was already bytes on its own. `config -z --get-all submodule.active` and
the name-only `--null` listings are still text, and neither can lose
a submodule declaration, since one reads pathspecs Git matched itself
and the others read keys without values. The judge
doesn't parse `HEAD`'s contents, so a structurally sound directory
holding garbage there still reaches discovery, where the inventory
blocks it generically and doctor stays quiet; parsing it by hand
would risk refusing layouts Git accepts, and an unborn repository
has to stay unblocked. Rust also needs no mirror, because its doctor
skips both walks and `share_submodules` refuses Rust create and
recycle outright, although its identity writer still says
"initialised but missing" for a dead module where Python now names
it. Nothing writes in either edition there, so that's a wording
difference, and the guide doesn't promise parity for it. Wrkslots takes 0.26.3, one patch above #3384
shared-submodule-worktree-pin at 0.26.2. The pair was authored at 0.30.1
and 0.30.2, and the assembler renumbered both in position above the
predecessor's 0.26.1 and kept that distance.

The number is surveyed rather than assumed. On 2026-12-23, 2,099 refs
held issue files through #3385, apart from a #9999 placeholder, and
one worktree among 557 registered ones also held #3385, with #3380
held only by an uncommitted worktree. #3386 appeared in no ref name,
commit body, issue history, worktree or recent scratch reservation.
