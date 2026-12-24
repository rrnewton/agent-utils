# Suite 1.0 exit packet: decisions for the owner (#3402)

[galaxy-preview mu-suite10] The prototype ran one team's real work through
typed minibeads assignments, and the cold reviews now sign their criterion.
This packet isn't an exit claim. It's the decisions that remain yours,
with the evidence beside each one, so the exit review can argue about
counters rather than rediscover them.

## What the evidence covers

Core, assignments, and disk each stand alone in a clean environment, and
dedicated validation steps run those walks. Real registries from three
released binaries read in place, core work arrives unknown, and thirteen drill
receipts cover takeover, torn events, merges, rollback, dependency cycles,
amending a writable set, interrupted recycling, and lock identity
(`scripts/suite10_drills.py` reported 13 passed, 0 skipped, 0 findings in the
`suite10-cycledrill` finish evidence). Human issues stayed byte-identical
through every cycle.
The counters carry denominators and windows, and what they say is below.

## What the exit review found, and where each stands

**The merge driver (fixed).** `mb merge-driver run` merged correctly and then
exited 1 for every real `git merge`, so git left clean merges conflicted.
Git passes the driver its working file as a bare temporary name
(`.merge_file_a1`), and the directory sync after the rename tried to open that
name's empty parent. A bare filename now lives in `.`. A regression test runs
the driver with bare names (it failed with `Failed to write ...: No such file
or directory` before the fix), the merge-driver end-to-end test passes all 35
checks against real `git merge`s at the tip, and `mb sync --jsonl <bare name>`,
which wrote through the same function, no longer fails. Three reviews called
this failure pre-existing because it also fails at the parent commit, and the
parent is on this branch: a red test in a touched subsystem is compared with
the branch base.

**A real out-of-set refusal (recorded).** The exit asked for dogfood, not only
the layer eval. On assignment `suite10-exitfix`, a writable-set check named
`ext/minibeads/CHANGELOG.md`, a real file outside the declared set, and was
refused (exit 65, journal event 205, `passed: false`, the path named). A check
of the files the change touches followed it and passed. The refusal is at the
check, which is where slice 1 enforces; this lane didn't attempt a finish
while the check was failing.

**The crossed counter.** `duplicate-and-stale-claims` is crossed: 2 rejected
claims of 44 attempts (4.5%), over the 1% line, both on 2026-12-23.
`duplicate` is 0, and the 42 successful claims fall on 42 different
assignments, so none was claimed twice. The counter can't see execution, so
"no two lanes ran one task" rests on that and not on an observation. Both
refusals (journal events 48 and 74) are a worker told in its dispatch that it
would hold generation 1, passing `--claim-generation 1` on its first claim of
an assignment still at generation 0; the same lane's bare claim succeeded
seconds later (events 49 and 75). The binary then read that flag as the
generation the assignment was at, and the fix is on this branch: `abc8e37` in
`ext/minibeads`, committed on 2026-12-24 after both refusals, fences a claim
on the generation it will hand out, so a first claim may pass 1 or omit it,
and the refusal says the flag can be omitted. Ten of the 42 claims postdate
that commit and none was refused, this audit's own claim among them (it passed
`--claim-generation 1`); which build each lane ran wasn't checked. The
crossing stays in the counter because the journal keeps its history. It
argued for a better claim default, which now exists, and not for a lead store
or a journal rewrite. The 44 attempts are about 29 hours of one team's
dispatch, so the crossing starts a decision and doesn't settle one.

## Counters need calendar time

Four of the five counters report insufficient data, and they're right to.
These numbers come from `mb assignment counters` and `mb assignment doctor`,
read on 2026-12-24 at 6:11 PM ET, and they move with every dispatch, this
audit's included. The journal spans about 29 hours (12:50 PM ET on 2026-12-23
to 6:10 PM ET on 2026-12-24) and holds 295 events on 42 assignments; doctor
exits 0 with no live trouble and lists the two refused claims above as
history. It holds 42 claimed dispatches of the 50 the ready-to-claim p90
needs (p90 so far 158 seconds); nine capacity samples (ten were recorded and
a correction superseded one), none taken beside idle workers elsewhere, so
none of the 14 window days has the sample that counter needs; and coverage
for handoffs and coordinator attention of 52,758 of 1,209,600 seconds (about
4.4%), which is the coordinator's own attestation for the first 14.7 hours,
12:50 PM to 3:29 AM ET. In that stretch the counters see no handoff crossings
in 42 dispatches and one 20-minute coordinator intervention. Another lane
can't produce two weeks of real dispatch, so three of these criteria wait for
the calendar: two weeks of real use and coverage someone vouches for.
Ready-to-claim isn't one of them: its window is the whole journal and it
needs only 50 dispatches, 8 more than it has. Shortening the two weeks is an
owner decision about the design. No counter argues for a lead store or a journal
rewrite today.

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

## Distance from main

Checked against main `e9a404769a` on 2026-12-24 and re-read the same day at
branch tip `b898d746fd`, from refs only (`git rev-list --left-right --count`,
`git diff --name-only`, `git merge-tree --write-tree`; nothing checked out or
built): the branch is 17 commits ahead and 65 behind, merge base
`1120ef7490`. It touches 506 files (349 of them store data under
`.minibeads`) and main touched 347 (208 under `vibe-talk`). Nine overlap by
name: seven agentctl sources, `validation/components.json` and
`validation/repository.dag.yaml`. A dry-run merge reports one textual
conflict, in `rs/agentctl/src/subagents/revive.rs`; the other eight merge
cleanly, and the merged `components.json` still parses.

Main has since moved. The local `origin/main` ref, updated by a push on
2026-12-24 at 4:49 PM ET and not refreshed for this audit, is `8938f95a01`,
54 commits past `e9a404769a`. Against it the branch is 17 ahead and 119
behind, with the same merge base and the same nine overlapping files, but a
dry-run merge conflicts in three: `rs/agentctl/src/client.rs`,
`rs/agentctl/src/subagents/revive.rs` and `validation/components.json`, and a
replay stops at the second commit, `04adf8b1b4`, on `components.json`. The
`client.rs` and `components.json` conflicts haven't been read, and nothing
below speaks to them.

The conflict is mechanical. Main added two parameters, `own_restart` and
`departure`, to `revive_once` and to the call that wraps it, and the branch's
#3402 hint turns that same call into a `match`. The resolution keeps the
branch's arms and passes the two new arguments, which main's enclosing
function already has in scope. A rebase onto `e9a404769a` meets it once: a
replay done in memory applies the first three commits cleanly and stops at the
fourth, `60ec0f2d55`, the only commit that edits the seven agentctl sources.
The `ext/minibeads` pin isn't a factor, because main never moved it.

Not checked: nothing was built or run on a merged tree. The branch changes
`ensure_headless_console_tab` and its `_automatic` variant to return
`Option<String>`. `e9a404769a` has no new callers of either, in sources or tests, so
it should still compile, but that is a reading and not a build. The replay
stops at the first conflict, so the thirteen commits after `60ec0f2d55` were
checked only as part of the whole-branch merge, which found nothing else. The
#3402 hint has no test of its own. Whether validate's component coverage
wants entries for files main added stays unknown until a gate runs.

## Named limits, not decisions

The fold trusts coordinator verbs by shape, directory sync stops one level
up, an identity-less old lock can still wedge the store, and identity only
protects a lock from contenders new enough to read it. A lock's release
checks its content and inode and then removes by path, so a replacement that
lands between the check and the removal still loses its lock. A mid-delete
crash can leave an allocation only a person can clear. Naming a file's
extents is still work the walk budget doesn't charge: it now stops at the
first extent that takes a tree's total past the whole content limit, inside a
file as well as between files, which bounds one tree (within a file every
extent but the last is whole filesystem blocks, and the entry budget bounds
how many files a tree has) and not a section of many fragmented ones. None
of these blocks the exit review, and none should surprise it.

No other team transitions before the exit review passes, and nothing here
migrates a live registry.
