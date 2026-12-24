# Suite 1.0 exit packet: decisions for the owner (#3402)

[galaxy-preview mu-suite10] The prototype ran one team's real work through
typed minibeads assignments, and the cold reviews now sign their criterion.
This packet isn't an exit claim. It's the decisions that remain yours,
with the evidence beside each one, so the exit review can argue about
counters rather than rediscover them.

## What the evidence covers

Core, assignments, and disk each stand alone in a clean environment, and
dedicated validation steps run those walks. Real registries from three
released binaries read in place, core work arrives unknown, and ten drills
cover takeover, torn events, merges, rollback, interrupted recycling, and
lock identity. Human issues stayed byte-identical through every cycle.
Capacity counters carry denominators and windows, though a few days of
prototype dispatch can't yet argue for a lead store.

## Decisions

**The systemd default.** A `systemctl` that isn't found gets the detached
form, a manager that isn't answering refuses, and an answering manager still
means an ordinary headless start writes and enables a user unit the core
contract says it doesn't create. "Isn't found" means not found on the
caller's `PATH`, so a stripped `PATH` on a systemd host reads as an absent
manager and quietly produces a detached lane with no unit and no
supervision, where a manager that was merely unreachable would have refused.
Flipping the default takes supervision from lanes that have it today and
needs an answer for installed units. We recommend deciding this with the
migration in the same breath, not as a fallback.

**Cycle edges decided by order.** Concurrent edges that close a cycle
quarantine whichever folds second, and the quarantined side stays claimable
with the conflict standing. Readiness built on half a cycle deserves a
coordinator decision. We recommend freezing cyclic conflicts the way
competing claims freeze, if you'd rather the coordinator see them.

**Git doesn't take the lock.** A checkout or rebase during a mutation can
swap files under a folded snapshot, and the merge freeze handles the result
afterward. Nobody should read "final inside the partition" as covering a
concurrent git operation. We recommend recording that limit rather than
building git coordination the prototype hasn't needed.

**Entry-heavy trees.** A tree that uses the section's entries up still keeps
the trees behind it that need a walk, because listing is real work and gets
charged, and the small trees behind it don't progress however many recycles
run while it stays. A content-oversized tree does the same for as many entries
as its listing took: its bytes are never charged, but its listing is, every
plan, so a neighbour that needs more than it left waits too, and only content
itself never starves content. What a plan can say about it is only what the
section learned. A tree that began with the whole section and ran it out is named as
bigger than any section. A tree that began after earlier trees spent part of
it is named as unknown: the budget ran out there, the plan can't tell whether
it fits alone, and it isn't covered while the trees before it keep spending
the section, so one oversized tree that stays leaves every entry-heavy tree
behind it unknown for good. A build tree whose first listing finished is
named as fitting a section of its own, or as needing more than one, or, when
the room was there for a second listing and the second ran out anyway, as
changed while it was listed. A per-tree
cap would strand two honest build trees that each exceed half the section,
and a test shows it. That refutes one design, not every design: remembering a
refusal across recycles, for example, isn't a share cap, and the prototype
hasn't tried it. Keeping the shared budget is the prototype's call, the
simplest one that leaves nothing deleted on a guess, and it isn't the only
alternative to stranding trees. The exit review can weigh it with the naming
now honest.

## Named limits, not decisions

The fold trusts coordinator verbs by shape, directory sync stops one level
up, an identity-less old lock can still wedge the store, and identity only
protects a lock from contenders new enough to read it. A lock's release
checks its content and inode and then removes by path, so a replacement that
lands between the check and the removal still loses its lock. A mid-delete
crash can leave an allocation only a person can clear. Naming a file's
extents is still work the walk budget doesn't charge: it now stops at the
first extent that takes a tree's total past the whole content limit, inside a
file as well as between files, which bounds one tree (at most the limit's
worth of extents, a filesystem block apiece at the least) and not a section of
many fragmented ones. None of these blocks the exit review, and
none should surprise it.

No other team transitions before the exit review passes, and nothing here
migrates a live registry.
