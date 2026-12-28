# Suite 1.0 exit packet: decisions for the owner (#3402)

[galaxy-preview mu-suite10] Seven decisions are yours. The prototype ran
50 claimed assignments for one team through typed minibeads assignments,
although only 41 of them went to a fresh worker, and Q5 explains why that
distinction matters. An earlier cold review signed its criterion for the
code it read, and a fresh reviewer has now read the cycle hold, amend verb,
and clock bounds that landed after it (see the December 27 update). This packet isn't an exit claim, nothing here
migrates a live registry, and no other team transitions before the exit
review passes.

| Decision | Recommendation | What blocks on it |
|---|---|---|
| Q1: systemd default | Detached for core, supervision opt-in, existing units kept | The core contract's honesty |
| Q2: git doesn't take the lock | Accept and document the limit | Whether 1.0 needs git coordination |
| Q3: entry budgets | Keep the shared budget; a person clears stuck trees | Whether starvation is acceptable |
| Q4: stale-claim denominator | Don't move the threshold; age the two refusals out | Reading a crossed counter fairly |
| Q5: calendar and execution | 14 days from Dec 25, 9 AM ET, with a volume floor | Three counters with no data yet |
| Q6: rollback scope | Prototype rollback plus a preserved journal for 1.0 | What a second team may rely on |
| Q7: cold review of new code | One fresh reviewer before the exit review | Cycle hold, amend, and clock bounds |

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

A merged dependency cycle no longer needs a design decision, though the
code still needs cold review (Q7). Concurrent edges that close a cycle now
hold every member instead of quarantining one edge by event order, doctor
names each edge's writer, and a coordinator ends the cycle with
`dep remove`. The remaining limit is named in the README: two coordinators
who each cut a different edge from the same base leave no edge at all.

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
while the check was failing. A finish-door refusal does stand in the
journal too, on `suite10-doorreceipt`, but honesty about its shape matters:
the coordinator claimed that assignment itself and staged the out-of-set
path on purpose, so the door refused a deliberate attempt with real
records rather than catching a worker's mistake. Q5 counts it among the
nine self-claims.

## Q1. The systemd default

**Your decision:** should an ordinary headless start install a service?
Today `resolve_detached` in `subagents/headless.rs` picks three ways. A
`systemctl` that isn't found gets the detached form, a manager that isn't
answering refuses, and an answering manager still means an ordinary start
writes, reloads, and enables a user unit. The core contract in the
lifecycle design's section 8.3, quoted in the eval's own header because
that design isn't in this tree, says core has "no journal, no hidden
service, and no warnings about tools that aren't there." The clean-environment
eval can only stage the first case,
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
   its contract, and a registry that wants supervision says so once in
   registry config. Registry config fits better than a profile, because
   supervision describes how a team runs its lanes rather than which model
   a lane uses, and restore has to find the answer without resolving a
   profile first. Units already installed keep running until their lanes
   retire.
2. **Keep systemd where it answers, and amend section 8.3.** Nothing
   changes for running teams, but core then does create a service, and the
   layer contract should say that plainly instead of the eval carrying a
   permanent finding.
3. **Refuse unless the caller chooses.** Honest, but it makes the first
   command a new user types fail over a distinction they don't have yet.

Relaunch already preserves most of what this decision would need.
`launch_wrapper` puts a lane back under its unit when one is installed and
the manager answers, so revive, turnover, and restore wouldn't strip
supervision from lanes that have it. The gap is a lane with a unit whose
manager isn't answering: relaunch falls back to detached today, while a
fresh start in the same state refuses. Whatever you pick, that asymmetry
should close in the same change, either by refusing or by naming the
fallback in the result.

Antigravity needs systemd supervision in every answer, and it already
refuses `--detached` by name. We haven't implemented any of the three.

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
run beside mutations, which is how the prototype actually ran. Accepting
the limit should be conditional on doctor naming it, because doctor's
notes today cover git pushes and merge freezes and don't mention
concurrent git operations at all. That sentence hasn't landed yet. Real
coordination is harder than it sounds, because git won't honour our lock
file: the options are wrapper verbs that own both sides, hooks, or
detecting that `HEAD` or the index moved and refusing after the fact.
Q5's sequencing follows this rule, so the rebase can't share the logging
checkout. None of the coordination options has evidence behind it yet,
because no real work has hit the race. If you'd rather not transition on an
unprobed race, the cheaper gate is a drill that stages a rebase beside a mutation and reports what
the fold does with the result.

## Q3. Entry budgets and the tree that stays

**Your decision:** should a person have to clear a stuck tree before its
neighbours can go? One locked section spends a shared budget of a million
entries and 2 GiB of hashed content across everything it walks, in
declared order. The budget is what bounds the lock hold: a full recycle
prices at about 100 seconds against a 120-second lock wait, and a test
fails if either budget grows without the wait. The entry rate behind that
price, 20 microseconds, is rounded up from a debug-build measurement at
load 37 of 316 threads rather than taken on a hot machine, so a recycle
at the bound on a busy host can outlast the wait while doing exactly what
it should. Exit 69 names the holder and is safe to retry.

The neighbours here are trees within one assignment, since `recycle` takes
an assignment id. No other lane waits behind a stuck tree, and no other
assignment's recycling is delayed by it. That makes the starvation a
housekeeping problem for one dispatch's disk rather than a team-wide one.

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
3. **A share cap on what one tree may spend.** We'd refuse this design,
   though it isn't every design: two build trees that each fit alone but
   exceed half the section would never recycle, and a test pins that side.
   Remembering refusals, the second option, doesn't have that problem.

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
  so both refusals leave it on January 6, the second strictly after 2:15 PM ET,
  since the window includes its edges. A reading after that shows 0 rejections, provided real claims still fall
  in the window and none is refused meanwhile. Q5's schedule already
  waits past that date, so this route costs nothing extra.

If you'd rather review sooner than Q5 allows, the alternative is accepting
the crossing as explained, on the record. The threshold's own words allow
that reading: crossing starts a decision rather than winning it.

## Q5. The calendar, and who actually runs it

**Your decision:** keep 14 days with the execution terms below, or change
the window knowing which counters lose their meaning? This question carries
more than a date. It also settles what the ready-to-claim denominator means,
how much real work the window must hold, who logs, what roster capacity
reads, and where the rebase happens. Answering only the date wouldn't leave
a schedule anybody can run.

### The denominator, disclosed

Ready-to-claim reads not-crossed at a p90 of 136 seconds over 50 claimed
assignments, and 50 is exactly the floor. Nine of those 50 are the
coordinator claiming its own work: the three still-open round parents, the
deliberate door receipt, three version bumps, a serializer review, and a
second drills lane. Excluding coordinator roles leaves 47, and excluding
self-claims leaves 41 fresh-worker dispatches, so either stricter reading
returns the counter to insufficient data. The plan's dogfood definition
says each task gets a fresh disposable subagent, which makes the fresh-worker
reading the one that matches the promise.

The durations say less than they seem to, whatever denominator you pick.
Six are zero seconds, 39 are at most 50 seconds, and the longest is 656,
because assignments get created when a worker is already being spawned. A
p90 of 136 seconds therefore shows that the journal doesn't slow claims
down. It says nothing about ready work waiting in a queue, since this
workflow never keeps one, and the capacity samples show the same shape:
most were taken at dispatch instants, with ready times of 0 to 6 seconds.
We recommend the exit report both numbers and judge the fresh-worker one,
which needs nine more fresh claims in history before it can answer at all.

### What the other counters need

| Counter | Reading now | What not-crossed needs |
|---|---|---|
| Capacity beside idle workers | 14 samples, 0 elsewhere, 0 of 14 days | An elsewhere sample in each of 14 day-buckets |
| Partition handoffs | 0 crossings of 50, coverage 52,758 of 1,209,600s | 99% coverage of the trailing 14 days |
| Coordinator attention | 20 minutes, 1 intervention, same coverage | 99% coverage of the trailing 14 days |

Coverage today is one attestation for the first 15 hours, December 23 at
12:50 PM ET to December 24 at 3:29 AM ET. 99% of 14 days leaves about 3.4
hours uncovered, so the gap since then can't be papered over. We also
shouldn't vouch for December 24 after the fact unless the intervention log
can be rebuilt from the journal and messages, because an attention log
nobody kept doesn't prove nobody intervened.

Every existing claim and dispatch ages out before January 8, which is why a
volume floor belongs in the choice rather than in the reviewer's head.
Without one, handoffs would need a single new dispatch for a denominator
and stale-claims a single new attempt, while capacity would read quiet
whenever nobody files work ahead of a worker.

### The executable terms we'd recommend

- **Start instant.** Coverage begins December 25 at 9:00 AM ET. That date
  is Christmas morning, and the packet should say so plainly. The arithmetic
  is unforgiving: 99% coverage arrives 14 days after logging starts, minus
  3.36 hours, so a January 8 review at 9 AM ET needs coverage to begin by
  December 25 at 12:21 PM ET. Starting at 9 AM leaves a few hours of slack,
  and any later approval slips the review hour for hour. Capacity buckets
  are more forgiving, since they're 24-hour buckets ending at the reading
  rather than calendar days. Coverage is the binding constraint.
- **Volume floor.** At least 20 fresh-worker dispatches inside the trailing
  window, and at least 50 fresh-worker claims in journal history, which the
  20 would satisfy on their own. Work counts only when a coordinator would
  have dispatched it anyway; if the holidays don't offer 20 real tasks, the
  window extends rather than the bar dropping. Note what the floor can't do:
  one refused claim among 20 attempts is 5%, so stale-claims will cross again
  on any single refusal, and Q4's explained-crossing reading may be needed
  anyway.
- **Logger and fallback.** `mu-suite10` logs, since it's the store's declared
  coordinator today, and coverage vouches need a declared lane. Before the
  start, a re-init declares `wrkbox` as a standing lane
  (`--standing-lane REGISTRY/wrkbox`), so a second lane can vouch if the
  first is down over the holidays. A timer may prompt for the daily vouch,
  but it shouldn't file one by itself, because the vouch asserts that entries
  were kept and a timer wouldn't know.
- **Roster source.** Capacity samples read `agentctl idle` joined with
  `agentctl list` for the harness registry, counting worker lanes that aren't
  coordinators or standing lanes, recorded as another partition with the
  roster command named as the source. Samples run at fixed times, twice a
  day, rather than at dispatch instants, which is what biased the current 14.
  You should still decide whether that proxy means enough: idle disposable
  lanes aren't really spare capacity, since a fresh worker can always be
  spawned when the machine and slots allow it. The honest alternatives are
  accepting the proxy, amending the counter to read admission instead, or
  waiving it until a second partition exists.
- **Sequencing.** Logging stays in this draft checkout, and the rebase happens
  in a separate copy that writes no assignment records. Q2's rule says git
  operations don't run beside mutations in the writing checkout, so rebasing
  here would either break that rule or pause coverage. The journal commits
  from the fortnight merge into the rebased copy at the end; new events are
  mostly new files with unique names, though config changes like the standing
  lane will need one deliberate merge.

The schedule, then, is coverage and twice-daily capacity samples from
December 25 at 9 AM ET, handoff and intervention entries as they happen, and
a daily coverage vouch. The journal spans the window on January 6 at 12:50 PM
ET, the stale-claim refusals age out strictly after 2:15 PM ET that day, and
the review reads the counters on January 8, provided the volume floor is met.
This fortnight runs through the holidays, so 14 calendar days may hold far
less real dispatch than an ordinary fortnight. If you want ordinary load, the
window should start in January instead, and the floor is what will tell us
whether the holidays were enough.

Shortening the window remains yours to choose, and its cost is specific.
Capacity's threshold is three qualifying days a week, two weeks running, so a
one-week window can't express it at all. Handoffs and attention would report
over half the evidence, and the stale-claim crossing would still be in the
window.

## Q6. What rollback promises

**Your decision:** is prototype rollback enough for 1.0, or does a second
team need a supported downgrade before it transitions? Deleting
`assignments/` from a copy of the real store left every human file
byte-identical and core working, so backing out doesn't damage the tracker.
What it doesn't preserve is dispatch history in a form anything else reads,
and an older `mb` isn't a downgrade path either: a new event kind like the
amendment fences every mutation on the store by name, deliberately, because
letting an old binary judge by a stale writable set would be worse.

We recommend 1.0 promise the modest version and say so. Before any team backs
out, its `assignments/` tree gets preserved whole beside the store, and the
counter and doctor readings at that moment get recorded with it. Nobody is
promised that an older binary will read the journal, and the exit review
judges whether that's acceptable for a second team rather than discovering it
afterwards.

Landing raises a neighbouring question about the journal itself. This
branch's store names its registry hundreds of times and carries a few local
scratch references, so committing assignment churn to a public repository is
a choice rather than a default. The packet you're reading carries none of
that; the branch under it does.

## Q7. Cold review of the code that landed after the review

**Your decision:** does the exit review need a fresh cold review first? The
exit review read agent-utils `68ce2dc1af` with minibeads `7799771`. Since
then the branch gained the merge-driver fix, the claim-generation fence, the
clock bounds on every recording verb, the amend verb, the cycle hold, doctor
wording fixes, and closed-pipe handling. Those tasks went to workers, and
their tests and mutation checks are real, but a worker's own tests aren't a
cold review. The cycle hold matters most here, since this packet presents it
as settled and it changes what readiness means across a merge.

We recommend one fresh reviewer over the delta from `7799771` to the tip,
with the cycle hold and amend verb as the centre of it, finishing before the
exit review reads the counters. It can run during the logging fortnight
without touching the store, which makes it nearly free in calendar terms.

## What this costs

These are rough lane estimates rather than commitments, and the fortnight is
the long pole either way.

| Work | Rough cost | When it can run |
|---|---|---|
| Q1 opt-in plus relaunch symmetry, Q2 doctor sentence | One lane, focused tests and core eval | During logging, outside the store |
| Roster sample script for Q5 | Half a lane | Before December 25, or samples stay manual |
| Logging itself | Minutes a day for the coordinator, plus dispatches | December 25 to January 8 |
| Q7 cold delta review | One fresh reviewer | During logging |
| Rebase: 586 files, three conflicts, unlanded minibeads | One lane, then a full gate | In a copy, during logging |
| Supported downgrade, if you ask for one | Unscoped, and probably the largest item | Before any second team |

The rebase deserves its own caution. Two conflicts are mechanical, one in
`revive.rs` isn't, and nothing has been built on a merged tree yet, so the
gate after it may well find work this estimate doesn't include.

## Update, December 27: the rebase and the cold review

Both pieces of the critical path ran, and neither started logging. The
branch now replays cleanly over current main in a separate copy, and a fresh
reviewer read the cycle hold and amend verb cold. What remains before anyone
lands this sits with the coordinator: one decision main created, a version
bump, and the owner's Q5 word.

**The rebase.** The copy sits at `5f30e86553`, 25 commits over main
`9c1cf1e9bd`: the replayed 23 plus two new ones, with the minibeads pin
unchanged. The replay stopped three times. Components and `client.rs` went
the mechanical way this packet predicted. `revive.rs` needed more, because
main had moved further: the core now returns custody on the error, so the
re-applied archived-lane hint names that custody rather than dropping it, and
the hint finally has its test. `tab_gardening.rs` was new since the December
24 audit, and the branch's missing-tool short-circuit now sits inside main's
timed detection. The merged tree builds: focused agentctl tests passed across
tab gardening, archived lanes, and the client suite, 182 assignment library
tests and 23 CLI tests passed, and the layer eval, thirteen drills, and core
eval all ran green on the real binaries. The full agentctl library, clippy,
and any gate didn't run. Against main the branch changes exactly one human
issue file, its own #3402, which is the useful tracker claim now that main
kept filing issues.

Two findings go to the coordinator rather than another rebase edit. Main's
automatic tab timer now warns on an ordinary start where no `systemctl`
stands, so this branch's clean-environment silence holds for `list` and
`status` and not for `start`; the core eval records that as a finding instead
of passing over it. And the version gate is red on the branch itself, because
the agentctl commit never bumped the version or wrote a changelog line.
Choosing minor against patch belongs with the landing, not with a conflict
resolution.

**The cold review.** The reviewer found no logic defect that must fix first,
and the exit review can rely on minibeads `438bb8d`, which is the reviewed
`633cd32` plus the three wording fixes below and nothing else. The cycle hold is identical in both merge directions and only a declared
coordinator can cut it; amendments retire checks across a merge; an older
binary fences mutations when it meets the amendment kind. What the words get
wrong is specific. An amendment racing a finish sometimes applies silently and
sometimes leaves a permanent doctor refusal, picked by event id, rather than
always moving nothing. Removing one edge doesn't end a group holding two
cycles. And the cycle hold adds no event kind, so an older `mb` isn't fenced:
0.29.0 listed a cycle member as ready and claimed it, which any readiness
claim in this packet has to carry, along with its neighbour: two coordinators
who each cut a different edge of one cycle leave both assignments ready with
doctor silent. All three statements now read that way in the README, the
`dep remove` help, and the conflict text itself, and 182 assignment tests
passed over the change. Should-fix items include a replayed
check-writable verdict under a reused operation id and a coordinator narrowing
that merge resolution drops silently. Tests, drills, hand-written events, and
parallel amend-versus-claim races weren't probed.

Q5's December 25 start came and went without the owner's word, so the
schedule below now reads by its formula: the earliest review is 14 days after
actual coverage starts, minus 3.36 hours, with the volume floor unchanged.
Nothing gets backfilled, and no other team transitions before the exit review
passes.

## Update, December 28: both adoption decisions are made

The coordinator decided the two items the December 27 update left open,
and the branch now carries both rather than asking again.

Main's tab timer keeps warning on an ordinary start without systemd. A
visible degraded state beats promised silence, so this branch doesn't
suppress the warning; instead the core eval names exactly that line, on
a start and nowhere else, as accepted behaviour. The same words on
`list`, `status` or `adopt`, a reworded warning, or a second absent-tool
line beside the accepted one all stay findings, which is what stops the
decision from becoming a blanket pass for missing-tool ambience. That
settles the warning only: Q1's larger question, whether an ordinary
headless start should install a service where a manager answers, is
still the owner's.

Typed assignments take a minor bump, since they add a feature. Agentctl
0.59.0 rides in the commit that earned it, because the version checker
judges each commit in the range and a bump at the tip wouldn't pass, and
every version copy moves with it.

Q5 hasn't moved. Coverage logging starts only after this branch lands,
with nothing backfilled, and the earliest review stays 14 days after
actual coverage begins, minus 3.36 hours.

## Distance from main

This section is dated December 24 and names the tips it read. Local main
hasn't moved since that audit; the branch has, to 22 commits ahead and 586
files against `8938f95a01`, with the same nine overlapping names. No
replay was run to refresh the conflict readings, since the rebase is the
work that will settle them.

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
