# Suite 1.0 exit packet: decisions for the owner (#3402)

[galaxy-preview mu-suite10] Five decisions are yours, and no code question
is hiding behind them. The prototype ran 50 real dispatches for one team
through typed minibeads assignments, and the cold reviews sign their
criterion. This packet isn't an exit claim, nothing here migrates a live
registry, and no other team transitions before the exit review passes.

| Decision | Recommendation | What blocks on it |
|---|---|---|
| Q1: systemd default | Detached for core, supervision opt-in, existing units kept | The core contract's honesty |
| Q2: git doesn't take the lock | Accept and document the limit | Whether 1.0 needs git coordination |
| Q3: entry budgets | Keep the shared budget; a person clears stuck trees | Whether starvation is acceptable |
| Q4: stale-claim denominator | Don't move the threshold; age the two refusals out | Reading a crossed counter fairly |
| Q5: calendar schedule | Keep 14 days, log from December 25, review January 8 | Three counters with no data yet |

Each question below states the exact choice, the evidence, and what your
answer changes. Q4 and Q5 interact: the calendar Q5 needs also settles Q4,
so they cost one wait rather than two.

## What the evidence covers

The layer eval walks one store in order: the core tracker alone, then
assignments, then a writable set without a scratch root, then disk
declarations, then rollback. Each addition leaves the layer below it
unchanged, and dedicated validation steps run those walks. Real registries
from three released binaries read in place, and thirteen drill receipts
cover takeover, torn events, merges, dependency cycles, amending a writable
set, interrupted recycling, and lock identity. Human issues stayed
byte-identical through every cycle, at hash `6ee6d228…` over 2,985 files.

A merged dependency cycle no longer needs your decision. Concurrent edges
that close a cycle now hold every member instead of quarantining one edge
by event order, doctor names each edge's writer, and a coordinator ends
the cycle with `dep remove`. The remaining limit is named in the README:
two coordinators who each cut a different edge from the same base leave
no edge at all.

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

## Q1. The systemd default

**Your decision:** should an ordinary headless start install a service?
Today `resolve_detached` in `subagents/headless.rs` picks three ways. A
`systemctl` that isn't found gets the detached form, a manager that isn't
answering refuses, and an answering manager still means an ordinary start
writes, reloads, and enables a user unit that section 8.3 says core
doesn't create. The clean-environment eval can only stage the first case,
so the third comes from reading the code, and the eval says so rather
than burying it in a pass.

"Isn't found" means not found on the caller's `PATH`. A stripped `PATH`
on a systemd host therefore reads as an absent manager and quietly
produces a detached lane with no unit and no supervision, where a manager
that was merely unreachable would have refused. The result does name the
form it ran (`wrapper_launch`), so the lane isn't misreported, but the
choice wasn't anybody's.

Three answers are on the table:

1. **Detached by default, supervision opt-in (recommended).** Core keeps
   its contract, and a registry or profile that wants supervision says so
   explicitly. Units already installed keep running until their lanes
   retire, because flipping new starts doesn't have to strip lanes that
   have supervision today. Harness registries like ours would opt in once,
   in config, rather than relying on what `PATH` happened to contain.
2. **Keep systemd where it answers, and amend section 8.3.** Nothing
   changes for running teams, but core then does create a service, and the
   layer contract should say that plainly instead of the eval carrying a
   permanent finding.
3. **Refuse unless the caller chooses.** Honest, but it makes the first
   command a new user types fail over a distinction they don't have yet.

Antigravity needs systemd supervision in every answer, and it already
refuses `--detached` by name. What this decision changes is only the
default for harnesses that don't care, plus what happens to installed
units. We haven't implemented any of the three.

## Q2. Git doesn't take the lock

**Your decision:** is a documented limit enough for 1.0, or does the store
need git coordination before anyone transitions? The store lives in a
checkout, and minibeads' lock excludes minibeads processes. A checkout,
rebase, or merge during a mutation can swap files under a snapshot the
serializer already folded. The merge freeze handles conflicting claims
after the fact, but nobody should read "final inside the partition" as
covering a concurrent git operation.

The reviewer didn't stage this, and neither did we. It's an argument from
what the lock excludes, so the honest statement is that the outcome of a
concurrent rebase is unprobed, not that it's safe or that it's fatal.

We recommend accepting the limit with two operational rules. One checkout
writes a partition at a time, and git operations in that checkout don't
run beside mutations, which is how the prototype's 50 dispatches actually
ran. Doctor should also name the limit in its notes, since it already
names the neighbouring ones about git pushes and merge freezes. Real
coordination is harder than it sounds, because git won't honour our lock
file: the options are wrapper verbs that own both sides, hooks, or
detecting that `HEAD` or the index moved and refusing after the fact.
None of those has evidence behind it yet, because no real work has hit
the race. If you'd rather not transition on an unprobed race, the cheaper
gate is a drill that stages a rebase beside a mutation and reports what
the fold does with the result.

## Q3. Entry budgets and the tree that stays

**Your decision:** should a person have to clear a stuck tree before its
neighbours can go? One locked section spends a shared budget of a million
entries and 2 GiB of hashed content across everything it walks, in
declared order. The budget is what bounds the lock hold: a full recycle
prices at about 100 seconds on pessimistic rates, against a 120-second
lock wait, and a test fails if either budget grows without the wait.

Content behaves well now. A refused tree's bytes are never charged, so
repeated recycles progress until only trees no section can cover remain.
Entries don't, because listing a tree is work done by the time it's
refused. A content-oversized tree with many names therefore spends entries
every plan, and the neighbours behind it that need a walk don't progress,
however many recycles run, until a person clears it or it shrinks. The
cold review staged exactly that: a 540k-name allocation kept a 500k-name
neighbour across repeated recycles, and a 21-entry neighbour that recycles
alone stays behind a 50-entry tree in the test's small section.

What the plan says about each tree is now honest. Oversized, fits,
changed, and unknown are separate states, and a tree the section couldn't
finish listing is never claimed to fit alone. The finish door carries the
same budget, and since a build tree is listed twice, a declared tree over
roughly 500k entries can't pass the door until it shrinks or the dispatch
stops declaring it. That ceiling is probably the part you'll feel first.

The alternatives, in rising cost:

1. **Keep the shared budget (recommended for 1.0).** Nothing is deleted on
   a guess, stuck trees are named with their cause, and clearing one is a
   person's act. Two honest build trees that each exceed half the section
   still recycle one per recycle.
2. **Remember refusals across recycles, or rotate the order.** A tree that
   was refused last time could go last this time, so neighbours get their
   turn without a per-tree cap. The prototype hasn't tried it, and it adds
   state that itself needs merging and ageing rules.
3. **A per-tree cap.** We'd refuse this one: two build trees that each fit
   alone but exceed half the section would never recycle, and a test pins
   that side.

Raising the budget is also available, but it buys headroom with lock hold
time, and no real tree in the dogfood came close to a million entries. The
ceilings came from staged reviews, not from work that hurt.

## Q4. The stale-claim denominator

**Your decision:** does a crossed counter with an explained cause block
the exit, and if so, which route uncrosses it? `duplicate-and-stale-claims`
reads crossed at 2 rejected claims of 52 attempts (read December 24 at
7:11 PM ET), over the 1% line. `duplicate` is 0, and the 50 successful
claims fall on 50 different assignments, so none was claimed twice. The
counter can't see execution, so "no two lanes ran one task" rests on that
and not on an observation.

Both refusals are the same explained defect, on December 23 at 1:33 PM
and 2:15 PM ET. A worker told in its dispatch that it would hold generation
1 passed `--claim-generation 1` on its first claim of an assignment still
at generation 0, and the same lane's bare claim succeeded seconds later.
The binary then read that flag as the generation the assignment was at.
The fix, `abc8e37` in `ext/minibeads`, fences a claim on the generation
it will hand out, and no claim since has been refused. The crossing argued
for a better claim default, which now exists, and not for a lead store or
a journal rewrite, because the partition was never disobeyed.

The code gives three routes, and only one of them is honest:

- **Move the threshold or drop the events.** We won't recommend it. The
  journal keeps its history, and 1% was chosen before anyone had data;
  renegotiating it over the first crossing teaches every later counter
  the same lesson.
- **Reach 200 attempts in the trailing window.** Two refusals stop being
  over 1% at 200 attempts, with no more than two rejections in either
  week. That's 148 more claims than the store has, and manufacturing
  dispatches to dilute a defect is exactly what the denominator exists
  to prevent. It also wouldn't read not-crossed before January 6 at
  12:50 PM ET, because uncrossed needs the journal itself to span the
  14-day window.
- **Let the refusals age out (recommended).** The window trails 14 days,
  so both refusals leave it on January 6, the second at 2:15 PM ET. A
  reading after that shows 0 rejections, provided real claims still fall
  in the window and none is refused meanwhile. Q5's schedule already
  waits past that date, so this route costs nothing extra.

If you'd rather review sooner than Q5 allows, the alternative is accepting
the crossing as explained, on the record. The threshold's own words allow
that reading: crossing starts a decision rather than winning it.

## Q5. The calendar schedule

**Your decision:** keep 14 days of real coverage and review on January 8,
or shorten the window knowing which counters lose their meaning? Ready-to-claim
is settled, since its window is the whole journal: not-crossed, p90 136
seconds over 50 claimed dispatches. The other three report insufficient
data, and they're right to.

| Counter | Reading now | What not-crossed needs |
|---|---|---|
| Capacity beside idle workers | 14 samples, 0 elsewhere, 0 of 14 days | An elsewhere sample in each of 14 day-buckets |
| Partition handoffs | 0 crossings of 50, coverage 52,758 of 1,209,600s | 99% coverage of the trailing 14 days |
| Coordinator attention | 20 minutes, 1 intervention, same coverage | 99% coverage of the trailing 14 days |

Coverage today is one attestation for the first 15 hours, December 23 at
12:50 PM ET to December 24 at 3:29 AM ET. 99% of 14 days leaves about
3.4 hours uncovered, so the gap since then can't be papered over: a window
containing it won't reach 99% until the gap mostly ages out. We also
shouldn't vouch for December 24 after the fact unless the intervention log
can be rebuilt from the journal and messages, because an attention log
nobody kept doesn't prove nobody intervened.

Capacity has a separate problem that needs your word on what "elsewhere"
means. Every sample so far named this store's own partition, so none
counts. The measure asks whether ready work sat beside idle workers in
another partition, and a one-team prototype has no other partition of its
own. A daily roster sample naming another team's idle lanes would be an
honest observation, and it migrates nothing, but somebody has to say which
roster is the source. Otherwise the counter should be amended for a single
partition, or waived until a second partition exists.

The schedule we'd run, if you keep 14 days:

1. **December 25:** start prospective logging. One elsewhere capacity
   sample a day at a fixed time, handoff and intervention entries as they
   happen, and a daily coverage vouch for both counters.
2. **December 25 onward:** a sample every day, including the review
   morning, since the trailing window drops the oldest bucket as it
   moves. Real dispatches as work offers them. A missed day pushes
   capacity by a day, because an
   unsampled bucket isn't a quiet one. The window also needs real claims
   and dispatches inside it, so a quiet fortnight with no work proves
   coverage and nothing else.
3. **January 6:** the journal spans the window at 12:50 PM ET, and the
   stale-claim refusals age out by 2:15 PM ET.
4. **January 8:** read the counters and hold the exit review. Coverage
   from December 25 reaches 99% of the trailing window late on January 7,
   so January 8 is the first morning every counter can answer.

Two cautions belong with those dates. This fortnight runs through the
holidays, so 14 calendar days may hold far less real dispatch than an
ordinary fortnight; if you want ordinary load, the window should start in
January instead. And the dates assume logging actually starts December 25.
Each day it slips, the review slips with it, since nothing here can be
backfilled honestly.

Shortening the window is yours to choose, and the cost is specific rather
than vague. Capacity's threshold is three qualifying days a week, two weeks
running, so a one-week window can't express it at all. Handoffs and
attention would report a median and an average over half the evidence, and
the stale-claim crossing would still be in the window. We recommend keeping
14 days and spending the wait on the rebase against main, which is real work
the branch needs either way.

## Distance from main

This section is dated December 24 and names the tips it read. The branch
and main have both moved since, and no replay was run to refresh it for
this packet, since the rebase is the work that will settle it.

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
