# Suite 1.0 dogfood log: typed assignments on real work (#3402)

[galaxy-preview mu-suite10] This log records the prototype running its own
subagents, with receipts, starting 2026-12-23. The design it tests is
`2026-12-23-suite10-typed-assignments.md` beside this file. One team only,
a designated prototype store rather than any live registry, and no other
team transitions before the exit review in that document passes.

The headline so far isn't that the cycle works, although it does. It's that
dogfooding found defects a design pass wouldn't have: a silent no-op that
broke the upgrade path, then a cold review that produced two "final" claims
at one sequence and an unrelated lane deleting someone else's scratch.
That's the cycle working as intended, and the log keeps the findings plain
instead of smoothing them over.

## How the dogfood runs

A coordinator assignment (`suite10-parent`) holds the prototype work, and
every real task since the CLI existed has run as a child assignment claimed
by a fresh disposable subagent. The worker claims its own assignment, writes
only its declared writable set, records evidence as it goes, and finishes
through the typed door. The coordinator then verifies independently,
harvests the handoff, closes the assignment, and recycles the scratch
allocation under its plan hash. Reports to the coordinating lane travel by
the normal inbox and get linked back by message id, since mail doesn't live
in the tracker.

Current lanes never entered the prototype. Existing work would enter a
reporting level as unknown rather than finished, and nothing in this slice
acts outside the journal, so there was nothing to migrate and nothing to
break.

## Receipts

### suite10-evals: the first full cycle, and the first defect

The eval worker claimed generation 1, wrote the clean-environment layer
evals inside a three-path writable set (76,913 bytes checked), recorded six
evidence entries, and finished with eleven history events and no refusals.
The generated line read `DONE: suite10-evals layer evals pass on the real
mb, all four stages (deliverables: layer-evals)`. Ready-to-claim took 14
seconds, mostly the brief travelling. The coordinator reran the eval
independently, harvested, closed, and recycled the 224K allocation.

The defect mattered more. A second `assignment init` silently ignored a new
scratch root, so a store that opted into assignments without one couldn't
gain recyclable allocations without hand-editing config. The layers are a
contract, and that no-op broke the basic-to-assignments-to-disk path in
practice on the first day.

Smaller friction from the same task: `mb init` ignores `--mb-beads-dir`,
the command history changes on every command including reads, a writable
refusal printed to stdout with "1 paths", and dispatch accepted an absent
task reference without a word in human output. The prototype store lives
apart from the repository's issues, so every assignment here points at a
task that was absent at dispatch. That's a real placement question the log
shouldn't lose: a designated store per registry needs its human issues to be
the same store, or task references stay unverified pointers.

### suite10-reinit: merge or refuse, never silent

Dispatched dependent on the closed eval assignment, which proved derived
readiness outside a test. Re-init now merges config a store lacks and names
what it added, refuses a different partition or scratch root by name before
anything reaches disk, and writes nothing for an identical call. The merge
test goes on to own and recycle a real allocation rather than stopping at
the config field. Twenty-five assignment tests passed, and the coordinator
reran them.

One observation deserves its own line. Rebuilding the tool that manages you
broke nothing, but nothing records which `mb` admitted which event either.
Version skew is a named decision in the registry, and the prototype
currently has no receipt for it.

### suite10-review: the cold review broke claims the docs make

A fresh reviewer probed the real binary and returned nine must-fix findings
with receipts. The lock race is the serious one: minibeads' stale-lock
reclaim deletes unconditionally, so twelve rounds of 24 claimants over a
dead-PID lock produced one round where two lanes both exited 0 and both
heard that their claim was final, at the same sequence. A serializer that
isn't one can't be patched at the assignment layer.

Authorization was the other headline. The generation fence only ran when
the caller supplied the flag, and nothing distinguished a coordinator, so
an unrelated lane released live work, added its own harvest evidence, and
recycled the scratch. Actors are self-asserted, so this was never a
security boundary; the protocol simply checked nobody, and the tests hid it
by calling their actor a coordinator.

The rest: a writable guard that passes on an empty path list and misses its
byte bound when files don't exist, a fold that isn't deterministic when
copies of one event tie on hash and sequence, guessable allocation markers
with a plan hash that covers no contents, a read-only assignment read that
ran transaction recovery and rewrote a human issue, an outbox that loses
dependent intents and spent-operation collisions, and caller-reachable
panics from huge leases. Plenty held too. A clean 16-process race gave one
holder, a killed holder recovered in 0.05s, offline claims refuse by name,
and human issues stayed byte-identical through the layer eval.

## Counters and costs, such as they are

Three assignments closed with no duplicate or stale claim refusals in normal
use, which says almost nothing: the contention that matters showed up in
probes, not in polite sequential dispatch. Ready-beside-idle-capacity and
coordinator attention stay unavailable, and the counters command says so
rather than printing zeros. Coordinator attention by hand was real but
small — a few commands per task to dispatch, verify, close, and recycle —
while the briefs themselves cost more than the bookkeeping.

Disk is the honest sore spot. The assignment store is 156K and allocations
recycle cleanly, but the debug build tree for minibeads reached 1.6G in the
nested worktree, and the prototype's writable sets don't include build
output today. A writable set that doesn't name the build tree doesn't bound
the bytes that matter. That goes on the exit review's disk criterion rather
than into a footnote.

Startup and teardown are cheap where the prototype owns them: dispatch and
claim are milliseconds of file work, and recycling is a plan check plus a
directory removal. Each mutation reloads and folds the whole journal to
assign a store-wide sequence, though. That's fine at this scale and the
first place to look if the log wants an argument for a tighter journal.

## Where minibeads helps, and where it fights us

Files a person can read earned their keep immediately. Every finding above
came with journal files the reviewer could open, tamper with, and replay,
and recovery reasoning stayed concrete. The coarse lock, atomic writes, and
the existing split between markdown issues and keyed JSON records meant the
assignment layer didn't need a second storage story.

The fights are specific. The parser drops unknown frontmatter on rewrite,
which is why history couldn't live in issue files even if we'd wanted it
there. The binary recompiles every module instead of linking the library.
Storage bootstrap writes config as a read side effect, and the issue reader
takes the store lock itself, so calling it while holding that lock would
deadlock against our own process. None of these argues for a database yet.
The journal reload per mutation and the lock's five-second timeout under
ordinary contention are the two that might, and the counters in the design
document say what evidence would count.

### suite10-mustfix: the doors check somebody now

All nine must-fixes landed in two commits, the lock first and the assignment
doors after it. The lock now links a fully written identity file into place
and judges an existing lock under a flock on that inode, so the file removed
is the file judged; the review's own probe gives exactly one winner in all
twelve rounds of 24 claimants, and a test races twelve real processes.
Holder work needs the holder and an explicit generation, coordinator verbs
need a declared coordinator lane, and harvest means an accepted finish that
collected outputs. Read-only reads never run core recovery, the outbox
flushes in recorded order and keeps what isn't ready, and huge leases refuse
by name instead of panicking.

The mid-assignment upgrade is the receipt worth keeping. The worker claimed
through the old opt-in fence, rebuilt the binary in place, and finished under
the new rules: the store read cleanly, its holder commands needed the
generation, and closing stayed the coordinator's because the worker's lane
isn't declared as one. Its allocation carried a pre-fix marker, which
recycling still honors for allocations the journal records, so the cycle
completed without hand-editing state. Nothing yet records which binary
admitted which event, though, and the exit review should ask for that.

Validation after the fixes: 125 library tests passed, including 54
assignment tests with 29 new regressions, plus the CLI and core regression
suites. The layer eval needed one edit — a declared coordinator and explicit
generations, which is the protocol becoming real rather than a test
accommodation — and all four stages pass on the rebuilt binary.

## What remains before the exit review

The exit review shouldn't run yet, and the list is specific rather than
vague. The agentctl core eval stays owed, because this slice doesn't touch
agentctl and mustn't claim that evidence. Build output needs to enter the
writable set before disk enforcement means anything. Duplicate sequences
from a merge stay a deterministic coin flip with a holder named, nested
unknown fields can still vanish invisibly, and the five-second lock budget
will read as failure under ordinary contention on a hot machine. A store
whose human issues actually live beside its assignments also needs a turn,
since every task reference here pointed at an absent issue.

Four assignments are closed, 54 events are recorded, and no current lane,
registry, or service was touched. That's a working prototype with an honest
defect list, which is what the first slice owed.

## Round 2: the repository store, core, disk, and merges

The coordinator approved the repository's own `.minibeads` for new prototype
assignments on this branch, with existing lanes untouched and a
byte-identical proof each cycle. The snapshot covers 2,985 human issue and
comment files, and every cycle below left their combined hash exactly where
it started. Task references resolve now, which quietly removes the round-1
placement caveat.

The move found its own prerequisite. A committed config can't carry an
absolute local scratch path, so relative roots now stay relative and resolve
against the beads directory, with allocations gitignored beside the tracked
journal. Two workers shared the store through in-place rebuilds of the binary
managing them, and the journal stayed contiguous with no lock refusal.

The agentctl core eval walks the headless small product for real — two agents,
a prompt queued behind a held turn and delivered exactly once, verdict prose
that retires nothing, revive resuming the recorded session, and a clean tree
afterward. It isn't green in the design's sense, and the eval pins five
findings rather than averaging them away: ordinary commands warn about
missing tools, the default headless start needs systemd, a failed interactive
start poisons list and doctor, `--pinned` vanishes for headless, and plain
revive doesn't mention `--archived`. Interactive coverage needs a product
seam, because harness resolution ignores `PATH` and would launch the host's
real harness. Old-record fixtures don't exist to test.

Merges stopped flipping coins. Independent work from one base folds on its
own, while competing claims freeze the assignment at its pre-merge state
until a coordinator resolves them, with the loser fenced at a fresh
generation. Unknown fields survive at every stored depth and editing a
nested one breaks the hash; the one level serde can't carry refuses by name.

Build output finally sits inside a bound. The check walks declared trees in
allocated bytes, a real cargo target measured exactly what `du` reported and
refused over its bound with exit 65, and recycling removes only trees this
store prepared. A tree that already held bytes gets bound and never claimed,
so naming a shared cache can't make it deletable. An older binary reads the
new records and preserves them, but it doesn't enforce them, which the README
states plainly.

Three round-2 assignments closed over 32 events, doctor is clean, and the
exit review still shouldn't run. Interactive core, old-record fixtures, and
reporting in place are the named gaps now, alongside capacity observations
the counters still can't make.

## Round 3: the delta, the seam, and a host failure

The cold delta review found twelve must-fixes, and the merge was the
headline: the freeze only covered claims at exactly one sequence, so an
unrelated dispatch on either machine escaped it. Claims contend causally by
generation now, with journal heads on every event, and unreadable events
fence mutations instead of freeing work to a third claimant. A recycle plan
also hung for over six minutes on the review's own allocation — a sparse
file and a FIFO, as it turned out — and it plans that directory in a fifth
of a second now.

Agentctl gained the interactive seam. `PATH` decides the harness after the
explicit override and before fixed locations, so the core eval starts a real
tmux lane running its own fake, proved from the pinned process rather than
the screen. Four of five findings flipped to pass, while the fifth stays a
finding on purpose: an ordinary headless start still installs a user unit
where a manager answers, and flipping that default wants an owner decision.

A host failure killed two workers mid-task and flipped file modes across the
submodule. The assignments said exactly where each one stopped, so the
coordinator abandoned them in history and fresh workers finished from the
partial work. Real registries from three released binaries now read in place
with no migration and no rewrite, defects included. Capacity observations
give the counters denominators and windows, reporting in place shows core
work arriving unknown while a manual stop succeeds over a live assignment,
and a redaction verb cleaned eight unpublished records that carried local
paths.

What stays packeted: backfill as a typed verb, live evals wired into
validation, and the systemd default. The exit review still isn't earned.

## Round 4: drills, wiring, and backfill

Six recovery drills pass on copies: an expired holder fenced by takeover, a
torn event fencing mutations while reads recover nothing, outbox replay,
offset claims frozen and resolved, rollback without assignments, and a moved
store keeping its relative scratch. Backfill is a named coordinator act held
from automation, and archived work can't arrive finished. Dedicated DAG
steps now run the live walks, so a skip can't stand in for one; a cold hosted
runner builds the pinned tracker through the issue-parse cache, and that
dependency is explicit.

Workers kept dying this round, and the store kept saying where. The
coordinator verified and committed one worker's code, wrote the drills
inline after two sessions ended without work, and probed the serializer with
16 claimants over six clean and stale rounds for exactly one winner each.
That probe isn't a cold review, because its author isn't cold. The cold
serializer review stays owed, alongside the systemd default, and no exit
review is claimed.

Two cold reviews then judged the serializer, and they agreed where it
matters: one winner in every race, a lock budget that didn't match its
critical sections, and holder identity that was only a PID. The fixes refuse
before repairing, freeze duplicate creations, record holder start time and
boot id under an elapsed ceiling, and let recycling record what it deleted.
Nine drills pass now, including a real interrupted recycle and a contender
in another PID namespace. The systemd default stays an owner decision, and
the exit review still isn't claimed.

A second cold pass left two blockers, and both are answered: an unknown
PID namespace reads as held rather than guessed at, and one shared budget
bounds what a recycle can hold the lock through. Ten event-driven drills
pass, including a contender whose `/proc` is masked. Cycle edges, git not
taking the lock, and the systemd default stay named, so this still isn't an
exit claim.
