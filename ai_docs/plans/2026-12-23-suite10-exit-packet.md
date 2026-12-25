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

Deleting `assignments/` from a copy of this repository's real store left all
2,985 human files byte-identical (hash `6ee6d228…`) and core `list`, `show`,
`create` and `close` working.

That rollback drill ran on a small synthetic store and only checked `mb list`.
On 2026-12-24 the assignment `suite10-realrollback` (#3402) repeated it on a
copy of the real store: `.minibeads` without `assignments/scratch` (19M; 2,878
issues) copied into the assignment's own allocation, then `assignments/`
deleted from the copy. The human hash is the sha256 of the sorted per-file
sha256sums of the 2,985 files under `issues/` and `comments/`
(`find .minibeads/issues .minibeads/comments -type f | sort | xargs sha256sum
| sha256sum`, run from the directory that holds `.minibeads`). It was
`6ee6d228aa33850a108fcc8e7e9346ac94558cdd5420e99cb706559ba2cc7500` on the real
store before the walk, on the copy before and after the delete, and on the real
store again at the end. On the copy, `mb list` matched the real store's output
byte for byte (2,878 of 2,878 issues), and `mb show agent-utils-1` matched (one
issue compared, not all). `mb assignment list` refused with "assignments aren't
initialized" and created nothing. `mb create` made `agent-utils-3403` and
`mb close` closed it: that file was the only one added, and the original 2,985
paths still hashed to `6ee6d228…`. The walk ran on the pinned `mb 0.32.0` build
`f06e5d15…` (commit `d2f30a1`, the build the help audit pinned), and again on
a rebuild made mid-task from a tree carrying another lane's uncommitted
`ext/minibeads` edits (`4d1e6134…`), with the same results. The script and
logs stay local to the lane. This is still a prototype rollback for its
authors, and not a supported downgrade path.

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
2026-12-24 at 4:49 PM ET and not refreshed for this audit (a `git fetch` from
this lane is refused by the proxy with a 403), is `8938f95a01`, 54 commits
past `e9a404769a`. Against it, at branch tip `dda66aeabb`, the branch is 18
ahead and 119 behind (`git rev-list --left-right --count origin/main...HEAD`),
with the same merge base and the same nine overlapping files, but a dry-run
merge (`git merge-tree --write-tree origin/main HEAD`, in memory, nothing
checked out) conflicts in three: `rs/agentctl/src/client.rs`,
`rs/agentctl/src/subagents/revive.rs` and `validation/components.json`, and a
replay stops at the second commit, `04adf8b1b4`, on `components.json`. All
three were read in full on 2026-12-24. Two are mechanical, meaning both sides'
text survives unchanged and the resolution needs no new decision. One isn't.

**`validation/components.json`: mechanical.** Both sides added test files at
the same spot in the `test_files` list of `repository-infrastructure`, between
`py/tests/test_rust_only.py` and `py/tests/test_validate_pin_set.py`, where
the base had nothing. Main added `test_standalone_cli.py` and
`test_sweep_test_mounts.py`; the branch added `test_suite10_drills.py`,
`test_suite10_layer_eval.py` and `test_suite10_reporting.py`. Keep all five,
and keep the list sorted: every string list of more than three entries in the
base file is, and git's union (main's two, then the branch's three) isn't,
because `test_sweep_test_mounts.py` sorts after `test_suite10_*`. The order is
`test_standalone_cli`, `test_suite10_drills`, `test_suite10_layer_eval`,
`test_suite10_reporting`, `test_sweep_test_mounts`. Applied in memory, the
union parses as JSON, that list has 44 entries, and every test file named in
the merged manifest under `py/tests` exists in the merged tree. No check that
requires the order turned up; it is the file's convention.

**`rs/agentctl/src/client.rs`: mechanical.** Both sides inserted a new
`#[test]` at the same point of the tests module, right after
`a_panicking_fixture_user_does_not_fail_the_next_one`: main's
`a_redraw_signals_the_harness_group_not_only_its_launcher` (#3412
agentctl-muse-settings-notice) and the branch's
`harness_resolution_takes_path_then_the_fixed_locations` (#3402). Keep both,
in either order, with a blank line between. Neither leans on the other: the
helpers each needs (`redraw_process_group`, which only main has,
`resolve_harness_executable_from`, which only the branch has,
`ProcessGroupGuard`, `SEQUENCE` and the imports) all resolve by name in the
merged file.

**`rs/agentctl/src/subagents/revive.rs`: not mechanical, and the reading
against `e9a404769a` below no longer holds.** Main restructured the function
the branch edited. `revive_with_mode` now only forwards to a new
`revive_with_mode_departure` (passing `own_restart` and `None` for the
departure), which calls `revive_once` once, and `revive_once` now returns
`Result<(Value, Option<FinishedQueue>)>`. The queue carry-over that used to
follow the call inside `revive_with_mode`, the code the branch's hunk sat in
front of, moved into `finish_revive`. So there is no text from the two sides
to keep together: git shows the branch's `match` arms as the other side of
main's new function. The branch's whole change to the file is one hunk (20
insertions, 2 deletions): `revive_once(...)?` becomes a `match` whose
`UnknownAgent` arm, when `newest_archive` finds a stopped lane's record,
returns "has no live record, but stop archived one: run `agentctl revive NAME
--archived`". Take main's side of both hunks whole, then re-apply that one arm.
Recommended placement is in `revive_with_mode`, around the forwarded call, with
the same guarded `UnknownAgent` arm and `other => other`. After the
`revive_once` call the departure function has no error exit of its own (its
only other `Err(` is a match arm on the drain), so the one error
`revive_with_mode` can see is `revive_once`'s, which is what the branch
matched, and the severing replace, which calls the departure function
directly (`revive.rs:10318` on main), keeps its behaviour. Putting the arm
inside the departure function would also work but would hand the hint to the
replace path. Everything the arm names still exists on main: `newest_archive`
(`revive.rs:1439`), `fail`, `AgentError::UnknownAgent` and the `Result` alias
with `AgentError` as its error; and main has no archived-lane hint of its own.

Against `e9a404769a` the one conflict, in `revive.rs`, was mechanical: main
added two parameters, `own_restart` and `departure`, to `revive_once` and to
the call that wraps it, and the branch's #3402 hint turned that same call into
a `match`, so the resolution kept the branch's arms and passed the two new
arguments. A rebase onto `e9a404769a` met it once: a replay done in memory
applied the first three commits cleanly and stopped at the fourth,
`60ec0f2d55`, the only commit that edits the seven agentctl sources. The
`ext/minibeads` pin isn't a factor, because main never moved it.

A rebase onto `8938f95a01` stops at `04adf8b1b4` (`components.json`, replayed)
and, predicted from where each commit inserts and not replayed, at
`60ec0f2d55` (all three files) and at `4fd70e946d` (`components.json` again,
because it inserts into the gap where main also added lines). `af023f7eda`
inserts far from main's lines. The `components.json` recipe is the same at
each stop.

Not checked: nothing was built or run on a merged tree. Only the
`components.json` union was applied, in memory; the `client.rs` and `revive.rs`
resolutions are readings. The branch changes `ensure_headless_console_tab` and
its `_automatic` variant to return `Option<String>`. Neither `e9a404769a` nor
`8938f95a01` has a new caller of either, in sources or tests
(`git grep ensure_headless_console_tab -- rs` finds 19 lines on main, on the
branch and at the base alike), so it should still compile, but that is a
reading and not a build. The replay stops at the first conflict, so the
commits after it were checked only as part of the whole-branch merge, which
found nothing else. The #3402 hint has no test of its own, and the `revive.rs`
resolution is where one belongs: stop a lane, revive it without `--archived`,
and expect the message. Whether validate's component coverage wants entries
for files main added stays unknown until a gate runs.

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
