#!/usr/bin/env python3
"""Admission control for validation gates: counting slots plus an exclusive class.

Drop-in replacement for the one-gate-at-a-time flock line:

    scripts/gate --base origin/main --keep-going
    scripts/gate --exclusive -- python3 vibe-talk/tests/read_aloud_blocks_browser.py

This checkout's `validate.py --json` runs straight through, with no queue,
preflight, ledger row or gate chatter on stdout: it's a plan, not a gate,
and its JSON is the whole point (#3242). A gated `commit` or `range` run
records the base that change actually names, never the default.

Shared gates run up to --slots (default 2) concurrently; each gate is already
boxed by the validation scheduler's own resource caps, so concurrency here is
admission, not scheduling. A per-host slots file (default
~/.local/etc/agent-utils/gate-slots.toml, override with $GATE_SLOTS_CONFIG)
holding `slots = N` caps every waiter at N, and is re-read on every poll, so
an operator can lower the host's limit (for example while disk is short)
without anyone re-queueing; with no file each waiter keeps its own --slots. An --exclusive run waits until nothing else is
running and blocks new admissions until it finishes, so load-sensitive steps
(timing-sensitive browser walks, solo shard reruns) never share the box.

Waiting callers print their queue position and elapsed wait. Every finished
run appends one JSON line to the state history for gates/hour and wait-time
measurement (`scripts/gate status`). Admission state lives outside the
repository (default ~/.local/state/agent-utils/gate-admission, override with
$GATE_ADMISSION_DIR; the old /tmp/dev-agent-utils-gate-admission is still used
while it is a real directory, until `gate admission-dir --migrate` moves it,
#2390); tickets and runs are files, reaped when their pid dies, so a killed
lane never holds a slot forever. Each state file is published whole (written
beside its final name, flushed, then renamed into place, #1954), so a reader
never sees a partial ticket.

Known-red verdict (#2114 gate-known-red-aware-verdict, #2536
known-red-by-signature): the versioned list validation/known-red.toml
names steps that fail on unrelated trees and clean main, each with
its tracking issue, its main control, an expiry at most 14 days ahead
and the signature of its failure (regular expressions matched against
the failed step's log tail). A failed step is labelled known-red only
when an unexpired entry names it AND one of the entry's signatures
matches its failure text; the ledger row records each listed step's
match (matched, new-signature or no-text) in known_red_match, and
known_red_steps and only_known_red count matched steps only. The gate
prints that verdict and names a listed step that failed in a new form,
so the coordinator can waive at once only what is truly known. An
unlisted, expired or unmatched failure is never labelled known-red;
expired matches are named in the log for renewal or removal.

Ledger identity (#957 gate-ledger-true-base): head_sha, tree_sha,
base_ref_sha and merge_base_sha are resolved at run start; base_sha is
the merge base when known. head_at_finish names a moved head. Additive
fields; older readers keep working. tree_sha is the working-tree hash.
A content-preflight refusal (#3142 gate-ledger-evidence-markers) carries
the same identity, read from the checkout the preflight ran in before it
ran and again after it failed, so a tree that moved mid-preflight records
invalid instead of naming one tree. A missing local-pass marker still
names no tree: it measured nothing. Every row also records
payload_started, whether gate.py created the gated command's process at
all (the containment wrapper included, since that's the boundary gate.py
controls). Refusals and a command it couldn't spawn are false; an abort
after the spawn is true. Rows written before #3142 haven't got the field,
and its absence isn't false.

Request spool (#3147 gate-request-spool): beside the ledger, gate.py
writes one bounded entry per run holding the effective argv, the modelled
environment by value and the rest by presence, the structured plan when
validate produced one, and the ledger row inline. The ledger has no argv,
so without the spool nobody can rebuild an invocation after the fact.
Nothing reads the spool yet, argv never leaves this host, and a spool
failure never changes a verdict. A recognised validate.py command that
doesn't name --evidence-dir gets one beside its step logs, which is what
gives the entry a plan to carry.

Step logs (#2078 gate-step-logs-kept): every admitted gate gets a log
directory outside the worktree (~/.local/state/agent-utils/gate-logs/
<run-id>, override $GATE_LOG_ROOT), passed to its command as
$DAGRUN_LOG_DIR (dagrun's per-step evidence is opt-in on that
variable), printed at admission, and recorded as the ledger row's
log_path. Retention is bounded: the newest $GATE_LOG_KEEP (default
20) directories stay, older ones are pruned when a gate finishes.
Before a directory goes, its journal.jsonl is archived whole and
gzipped to gate-journals/<run-id>.jsonl.gz beside the log root
(override $GATE_JOURNAL_ROOT), so the per-step wall, CPU and memory
peak outlive the logs; a journal that cannot be archived keeps its
directory and says so. The admitted command also gets
$DAGRUN_PROFILE_DIR pointing at profiles/ beside the ledger, unless
the caller already chose a store or turned profiling off, because
the repo-local default fragments across worktrees and dies with them.
Dagrun drops that variable from its steps, so tests a gate runs never
write the durable store.

Host load (#2747 gate-journal-load1-per-step): the runner records
host load1/load5 in its journal at each step's start and end
(`load1_start`/`load5_start`, `load1_end`/`load5_end`, plus the
step's `load1_min`/`load1_max` and its `load1_hist` sample histogram
over its samples; journal values are two-decimal strings, null when the
loadavg source is unreadable). The ledger row summarizes the
samples as numeric `load1_min`, `load1_median`, `load1_max` and
`hot_whole_run` (true only when every sample is at or above 237,
75% of 316 threads; null when no sample was recorded). The median
is weighted by step samples, not by wall time. The summary
covers step lifetimes only; preflight and gaps between steps are
unsampled. The fields are additive; older readers ignore them.

Red-step evidence (#2409 gate-red-step-logs-kept): when a gate or
rerun has failed or NO_RESULT steps, it copies those steps' logs and
their journal lines (test boundaries included) to
<evidence root>/runs/<run-id>/ with a manifest.json, before the
pruning above, and records that directory as the row's evidence_path
(null otherwise). The evidence root is $GATE_EVIDENCE_ROOT, else
gate-evidence beside the gate-log root. Each log keeps at most
$GATE_EVIDENCE_LOG_CAP_BYTES (default 2 MiB: its head and tail, the
cut marked); entries older than $GATE_EVIDENCE_MAX_AGE_DAYS (default
30) go, then the oldest until the root fits $GATE_EVIDENCE_MAX_BYTES
(default 1 GiB). Best effort: a failed copy is printed and never
changes the verdict or the exit status.

When a run finishes and has released its slot, it prunes this checkout's cargo
target dirs of builds nothing can reuse, under cargo's own locks, and reports
the bytes before and after, both under the target dirs and allocated on the
host to the slot image behind them (#940; `scripts/gate.py prune --help`).
--no-prune or GATE_PRUNE_TARGETS=off skips that; GATE_TRIM_COMMAND, when set,
runs after a prune that freed anything, for images mounted without online
discard (for example `wrkslots image trim agent SLOT`).

An admitted run's command runs in its own process group. SIGTERM, SIGINT or
SIGHUP to gate.py forwards SIGTERM to that whole group, waits a grace period
($GATE_ABORT_GRACE_S, default 10 s; twice that for a top-level gate, so a
nested gate can stop its own group first), then SIGKILLs whatever is left,
releases the slot and records the run as `aborted` in the ledger, so a
stopped gate never leaves dagrun and its steps running outside admission.

An admitted run's children see $GATE_ADMISSION_RUN_ID, and never inherit the
host's wrkslots Rust-readers routing opt-in (see `_child_environment`). Their
Python is the gate's too (#3445): output is unbuffered whatever the launching shell
said, the interpreter switches that change what a program does don't travel,
and where the toolchain lives still does. A
gate invoked from inside an admitted run (validate.py's gate-exclusive phase) releases the
parent's slot before queueing: the parent is blocked on that call, so holding
its slot would deadlock, and the nested call must still wait for — and block —
every other gate as a fresh exclusive ticket.

Per-host blackout windows (#907): a gate must not START inside a configured
window (the shared gate host has a neighbour's nightly job). Windows come
from a per-host file that is never synced between hosts
(default ~/.local/etc/agent-utils/gate.toml, override $GATE_BLACKOUT_CONFIG):

    [[blackout]]
    start = "00:15"
    end = "04:00"
    timezone = "America/New_York"
    reason = "neighbour nightly job"

With no file there is no blackout; a malformed file refuses every start with
a clear error. A gate requested inside a window queues and waits it out,
starting when the window ends, so nothing runs in the window and the lane need
not resubmit; --no-wait-blackout refuses instead (exit 78), naming the window,
its reason and the next allowed start. --ignore-blackout overrides and is
recorded in the ledger. A ticket queued before a window begins likewise keeps
its place and is granted only when the window ends. Running gates are never
touched.

Memory floor (#2062): a gate must not START while starting it would
leave the host below its shared memory floor. The floor is the single
host file both teams read (~/.local/etc/host-limits/memory-floor.toml,
override $MEMORY_FLOOR_CONFIG; the reader and file contract live in
scripts/memory_floor.py): admit when MemAvailable - this job's need >=
floor(class), heavy = max(64 GiB, 10% of MemTotal), light = 16 GiB.
This gate's need is its MemoryMax when a launcher passes one
($GATE_MEMORY_MAX_GIB), else the measured peak recorded in the ledger,
else 32 GiB heavy / 8 GiB light cold-start. Class is heavy for a full
validation, build or test run, light for a `--rerun --selected` single
step (--memory-class and $GATE_MEMORY_CLASS override; --exclusive is
always heavy). A missing floor file means the agreed defaults; a
malformed file or meminfo refuses the start (exit 2).
Waiting is poll-driven, observable, recorded in the ticket, history
and ledger as memory_waiting/memory_wait_s, and never counts against
--wait-timeout. Running gates are never paused: start-only, exactly
like blackout windows and deferral.

Disk admission (#3485 backed-production-admission): a gate reserves its
disk need from a pool's ledger at grant time, never at enqueue, because
a queued ticket holding bytes idle is how a queue turns into a deadlock
with good manners. Pools come from the single host file every client
reads (~/.local/etc/host-limits/disk-pools.toml, override
$DISK_POOLS_CONFIG; the file contract and the ledger live in
py/wrkslots/pooladmission.py, which gate.py imports lazily and only
when that file exists). With no pool file, or no pool whose gate_roots
match this gate's cwd, admission is inert: one lstat, and the ticket is
byte-identical to one an older gate.py would write, although status and
queue still print one line saying whether disk admission is on,
and history, the ledger and the spool carry additive null disk fields
an older reader ignores. A malformed pool file, a dangling symlink
included, refuses a fresh start by name (exit 2), like a malformed
blackout file, and a backed gate pool refuses by name too, since
gate.py has no backed image lifecycle or qgroup evidence to judge it
with; ledger-only pools are the production door today, and status and
refusals say so. The gate judges its declaration early, so a bad file
costs no preflight, and then judges it again immediately before the
enqueue: that second answer is the ticket's, which is how a pool an
operator rolls out during a long deferral or preflight still catches
the gate. At enqueue the gate declares its need from the pool's
gate_classes table, whose two keys are the admission classes
themselves: `shared` for the default counting slots and `exclusive`
for a gate that runs alone, each a positive byte count for one gate
(heavy and light are the memory floor's classes and price no disk),
with the ledger's control directory and the pool
file's digest frozen beside it — --disk-need-bytes may raise that need
but never lower it below its class floor, and the required numbers
have no code defaults — and a need no empty pool could satisfy refuses
by name before the ticket exists, so nobody waits behind it. The grant
then reserves inside
try_grant, under the admission lock and only then under the pool's own
flock (gate before pool, one direction only): reserving outside the
admission lock would let a ticket behind the head steal the bytes its
grant order promised the head. Inside a tier the reserve also protects
the declared needs of the same-pool tickets ahead, so a later ticket
takes bytes only when the head's need still fits beside it; that covers
a head parked in its memory wait as well as one already disk-waiting,
while a defer-waiting ticket still blocks nobody (#2064). A ticket
ahead whose reserve already landed isn't protected a second time,
since the ledger counts it itself. A gate that doesn't fit waits
visibly as disk_waiting — the ticket's current blockers, in the style
of defer_waiting, beside the history and ledger rows. Everything from
the first refused attempt until another wait takes over or the grant
lands is disk time, the defer and memory probes on the way to each
attempt included, so disk never spends --wait-timeout a poll at a
time; only the probes before anything named disk are queue time. A
busy pool flock reads as disk_waiting too, because every locked pool
verb the gate calls carries a brief lock timeout rather than freeze
the whole queue under the admission lock. A genuine nested gate whose
live parent already
holds the pool's reservation doesn't reserve again, because charging
the phase too could leave it waiting on bytes only its blocked parent
could return, and a pool file that turns malformed or goes away
mid-run warns instead of killing that phase. Running gates are never
paused, the lease running out mid-gate is only ever an ask in the pool
ledger, and every exit from the reserve landing onwards — the run's
finally, a failed commit or run record, a queue abandon, setup
meeting ENOSPC, a signal at exit — releases the row or says loudly
why it couldn't; a failed release never changes the exit code. The
pool file is read again at each grant attempt, so a corrected budget
reaches queued gates, while doubt — the file gone or turned malformed
mid-queue, the declared pool no longer matching, its ledger moved to
another control directory, missing evidence — pauses the grant by
name in disk_waiting rather than reading as zero, overselling one
budget across two ledgers, or killing a ticket that waited hours.
`gate.py status` and `gate.py queue` show whether disk admission is on
and what each disk-waiting ticket waits on. Mixed versions: an older
gate.py ignores the disk fields entirely, so it reserves nothing for
its own gates, protects nobody's bytes and can still win a freed slot
until it drains; the ledger's summed budget still can't be oversold by
the clients that do reserve, since each of their reserves re-judges the
whole sidecar sum under the pool flock.

Merge-queue deferral (#1406 gate-defer-merge-queue): a gate must not START
while a host-protected validation outside this repository is running, because
synthetic or heavy load during it can eject a good change on CPU inflation
(2026-11-11). The protected units are host configuration, never repository
configuration: a per-host sibling file (default
~/.local/etc/agent-utils/gate-defer.toml, override $GATE_DEFER_CONFIG) holding
`defer_unit_pattern = "<glob>"` and optionally `owner_defers = true/false`;
$GATE_DEFER_UNIT_PATTERN is the test and override hook and wins. A sibling
file, not a new key in gate.toml or gate-slots.toml, for the same reason as
the phase-priority and interleave files: older checkouts refuse or cap on
unknown keys in the shared files. The other team's unit name never appears in
this repository, so the tool stays neutral. An empty or unset pattern means
no deferral. The same host file may name a measurement-holds directory
(`defer_holds_dir`): it holds `<name>.json` declarations, each naming a
marker file (`marker_file`, or `status_file`) and a `max_hold_seconds` cap,
and a hold is in force from the marker file's last `WINDOW-START <UTC>`
line until a later `WINDOW-END`
line, capped at `max_hold_seconds` after the start. That small file contract
is reimplemented here, never imported, and the declaring team's name and
paths stay in host configuration. Holds fail closed: a declaration or
status file that cannot be parsed counts as an active hold, and `status`
names the file and the problem; an empty or absent directory holds no
holds. A host may also set `defer_quiet_command`: exit 0 means OK to run,
and any other exit (or a command that cannot run) defers, again failing
closed. While any signal is in force, a new gate waits before its
preflight and again before its grant, so its command never runs during the
protected validation; its ticket records `defer_waiting`, and `gate.py
status` and `gate.py queue` show the deferred gate and what it waits on.
Waiting is poll-driven ($GATE_DEFER_POLL_S) with no wall-clock budget that
can fail the gate (owner rule 346): deferral time never counts against
--wait-timeout. A gate already running is never paused: freezing the
validation scheduler mid-step would stall the timers and file-system state
its steps own and could itself cause the timeouts deferral exists to
prevent, so deferral is start-only, exactly like blackout windows. Owner
priority (#1180) defers too by default — CPU inflation harms the protected
validation whoever asked for the gate — unless the host file sets
`owner_defers = false`. A malformed defer file refuses a start (exit 2),
like a malformed blackout file; if systemctl itself cannot be run, the gate
warns and proceeds rather than wait forever on a broken probe.

Config reload (#2064 gate-defer-config-reload): the defer settings are
re-read on every defer poll and at admission, so dropping or adding a
signal in the host file reaches gates already queued at their next
poll. A file that turns malformed mid-wait keeps the last good
settings with a logged warning — protection is neither dropped nor
fatal to the waiter. A defer-waiting ticket holds no slot and blocks
nobody: admissible tickets behind it are granted, and the deferred
ticket takes its place in grant order again when its deferral clears.

Patterns, exclusions and observe mode (#1489 gate-defer-patterns-and-observe):
`defer_unit_pattern` also accepts a list of globs
(`defer_unit_pattern = ["<glob>", ...]`); a gate defers while any listed
glob matches an active user unit, exactly as with the single-string form.
`defer_unit_exclude = ["<glob>", ...]` names units a broad glob would catch
that must never defer — always-active or failed units, for example a
worker unit that is always running: an excluded name is removed from the
matches before anything defers, so excluded names never defer. Matching
stays against active user units only (the per-pattern
`systemctl --user list-units ... --state=active` probe). `defer_mode` is
`"enforce"` by default; with `defer_mode = "observe"` the gate never waits
on deferral: at each point where enforce mode would wait (before the
preflight and before the grant) it checks once, and when a signal would
have deferred it appends one JSON line — UTC time, gate id, and which
signal fired (unit names, hold labels, the quiet-command result) — to the
observe log (default ~/.local/state/agent-utils/gate-defer-observe.jsonl,
override with `defer_observe_log` in the host file or
$GATE_DEFER_OBSERVE_LOG; $GATE_DEFER_MODE likewise overrides the mode),
then proceeds at once. A host can therefore watch what would defer before
enforcing it. `gate.py status` and `gate.py queue` show the defer mode,
and in observe mode the log path. Malformed new keys (a non-string list
element, a non-list `defer_unit_exclude`, a `defer_mode` other than
"enforce"/"observe", a non-string `defer_observe_log`) refuse the start
with exit 2, like every other malformed defer key.

Shared measurement holds (#1521 gate-defer-shared-measurement-holds): in
addition to `defer_holds_dir`, a gate reads the shared holds directory
(host key `defer_shared_holds_dir`, default
~/.local/state/measurement-holds, empty string disables it;
$GATE_DEFER_SHARED_HOLDS_DIR overrides per key). Each `<name>.json` there
holds {"schema_version": 1, "marker_file": <path, usually the JSON
itself>, "max_hold_seconds": N, "owner": "<team>/<agent>", "reason":
"...", "started_at": "<UTC ISO>"}; the hold is in force from `started_at`
until `started_at + max_hold_seconds`, subject to the marker rules below.
`max_hold_seconds` must be finite, positive and at most 366 days.
Owner-aware exemption: a gate whose $GATE_MEASUREMENT_OWNER equals a
hold's `owner` is not deferred by that hold (its own gate and `--rerun`
load checks are not held by its own measurement), while other holds
still defer it. Expired holds (cap already passed) never defer, in
either directory, and each is reported once — a stderr line plus the
report state file ~/.local/state/agent-utils/gate-defer-hold-reports.json
(override $GATE_DEFER_HOLD_REPORT_STATE) — so its owner cleans it up; a
hold ended by a `WINDOW-END` line is ended, not expired. Malformed
shared holds fail closed: unparseable JSON or missing/invalid fields
DEFERS, naming the file and the parse error, and is re-reported every
hour it persists, so a badly written hold cannot silently ruin a
measurement or silently block forever. A missing marker file counts as
expired only when the hold has no future end (cap already passed);
otherwise it defers and is reported hourly like a malformed hold. The
same expiry and fail-closed rules apply to `defer_holds_dir` holds.
`gate.py status` shows shared holds with owner, reason and remaining
time, and marks exempted and expired holds.

Rerun tickets: --rerun marks a short solo rerun of a few already-run steps
(at most RERUN_MAX_STEPS `--selected` steps). Since #1260 it runs in the
shared class unless a selected step is declared timing-sensitive in the
DAG (`gate-exclusive`) or is unknown to the DAG, which fails closed to
exclusive. It sorts
ahead of every ordinary ticket (FIFO among reruns) and still waits for running
gates to finish, so a two-minute rerun no longer waits behind every gate queued
after the one it repeats. $GATE_BLACKOUT_NOW (ISO 8601) overrides the clock
for tests.

Exclusive-phase priority (#1146 gate-exclusive-phase-starvation): that same
unbounded rerun priority starved a full gate's nested exclusive phase, which
queues as a fresh ordinary exclusive ticket. When the phase-priority switch
is on, a genuine nested exclusive gate — $GATE_ADMISSION_RUN_ID naming a
parent whose runs/ ticket is present and whose holder is still alive, the
liveness `_reap` applies before every grant — enqueues with the rerun
ordering mark (the ticket's `rerun` field, which every client generation
already sorts by) plus `nested_phase` and `phase_priority` fields naming the
phase and the switch source. No ordering rule changes: tickets queued later
cannot pass it, and the only reruns that can precede it are those already
waiting when it enqueues. The mark is only the ordering field. Every other
reader of `rerun` keys off the caller's own --rerun flag or the run's class,
never another ticket: the RERUN_MAX_STEPS check and the preflight skip run
only for an explicit --rerun (a phase's five steps keep the nested
preflight wording), blackout handling follows the parent admission, the
ledger kind still derives from the class, and an older client reading a
marked ticket does no max-steps or blackout judgement of it — it only sorts
it, exactly as it sorts a rerun. The switch defaults off: $GATE_PHASE_PRIORITY
(1/0) is the test and override hook and wins; otherwise a per-host file
(default ~/.local/etc/agent-utils/gate-phase-priority.toml, override with
$GATE_PHASE_PRIORITY_CONFIG) holding only `phase_priority = true` turns it
on; a malformed file means off and says why, never refusing a gate. It is
read once at enqueue, so flipping it never rewrites a queued ticket.
Rollout is the coordinators': land with the switch off, watch
`gate.py queue --explain` for a day, enable the first host in a quiet
window, then the second after a clean day.

Owner priority (#1180 gate-owner-priority): work the owner asked for must
not wait behind every earlier ticket. `--priority owner` (or
$GATE_PRIORITY=owner) with a required reason (--priority-reason or
$GATE_PRIORITY_REASON, such as "#286 owner UI fast-track") records
`priority`/`priority_reason` in the ticket and sorts it ahead of every
queued ticket — owner tier first (FIFO inside it), then the rerun tier,
then ordinary FIFO. It never preempts a running gate or a gate already in
its exclusive phase: it only wins the next grant decisions. A genuine
nested exclusive phase of an owner gate inherits the tier from its live
parent's ticket; other children never see $GATE_PRIORITY (stripped from
the child environment), so the tier cannot leak into unrelated gates.
Owner arrivals can in principle starve ordinary tickets for as long as
owner work keeps arriving; that is the stated policy, and every use is
visible in `gate status`/`gate queue` and recorded in history and the
ledger with its reason.

Rerun fair lane (#2085 gate-rerun-fair-lane): a --rerun ticket (a few
steps, minutes long) otherwise queues in grant order behind full
gates for hours. After a promotion age (default 30 minutes;
$GATE_RERUN_PROMOTE_MIN minutes, or `after_minutes = N` in
~/.local/etc/agent-utils/gate-rerun-promote.toml), the single oldest
aged rerun is marked `rerun_promoted` in memory by tickets() — one
promotion per slot-free cycle — and grant_blockers lets it take a
slot that is actually free ahead of ordinary tickets, never ahead of
the owner tier, never preempting a running gate. Full gates keep
FIFO among themselves, so they cannot starve.

Admission fairness (#1219 gate-admission-fairness, interleave):
admission stays tier-first (owner, then rerun-marked, then ordinary,
FIFO inside each tier) with one added rule: after N consecutive
owner-tier admissions (N from the host setting below, default 2), if
any non-owner ticket is waiting, the oldest non-owner ticket is
admitted next. The shared ordering function computes that from the
admission history plus the current runs by `started_at` — the
trailing consecutive genuine-owner admissions — and rewrites and
promotes nothing, so an older waiter that ignores the rule just sees
FIFO-by-tier, the flock around check-and-write is unchanged, and the
slot cap cannot be exceeded. A ticket marked with an `interleave:`
reason by an external stopgap is a normal ticket for ordering and
counting, never owner tier. Tickets also record their cwd (a field
older code ignores); `gate queue` prints position, class, priority,
age and cwd, and a warning names the oldest normal wait over two
hours, in the queue view and in a waiting gate's own output.
Stale exclusive phases (owner reply 346, 2026-11-10): the owner tier
already sorts ahead of a phase-priority-marked phase, but a waiter from
a tree that predates the owner tier sorts by the rerun mark alone and
can grant its own phase first. A queued, unstarted exclusive phase over
only the five cross differentials disabled by default (#1249
cross-differentials-robust) is therefore stale: reaping drops it (and
records `stale-disabled-phase` in history), and a fresh one is not
queued at all. An explicit --rerun, and a phase validate.py marks as a
deliberate `--cross-differentials` opt-in
($AGENT_UTILS_CROSS_DIFFERENTIALS=1, recorded on the ticket), are never
stale. Running phases are never touched.

Mixed versions: every slot runs its own checkout's gate.py, and older
waiters ignore the priority fields entirely, as they ignore the disk
fields above — an older client reserves no bytes and protects none, so
disk admission covers the gates that run this build while the pool
ledger keeps their summed budget honest. The slot cap is unaffected:
a grant still re-reads runs/ and writes the new run file inside one
flock-held critical section in every client generation, so two processes
can never both admit past the cap — ordering disagreements change who
wins a freed slot, never how many run. Strict owner-first ordering holds
among waiters running this build; an older waiter can still win the race
for a freed slot until it drains (waiters are per-gate processes). The
same change makes shared FIFO real among new waiters: a shared waiter now
counts the shared tickets ahead of it in grant order against the slots,
instead of racing every other shared waiter's 1s poll when a barrier
lifts (the 2026-11-09 8:54 PM ET jump, where a ticket queued at 8:49 PM
started while tickets queued at 6:15 PM still waited).

`gate.py queue [--explain]` lists running runs and queued tickets in grant
order; --explain says for each ticket why it waits: the running runs and the
tickets ahead of it (and why each is ahead), a full shared box, or an active
blackout — including a starvation line when rerun tickets queued after an
unmarked exclusive-phase ticket stand ahead of it.

Preflight: before a top-level run takes a ticket, it runs the repository's
deterministic content checks on this checkout (PREFLIGHT_STEPS: the
client-name guard and the package contract, whose standalone-docs rules and
test censuses fail the same way every time) through the validation graph, in
about 20 seconds. When the change (committed since the merge base with the
command's --base, default github/main, plus uncommitted and untracked work)
touches `.minibeads/`, the pinned-mb issue reader runs too, and when it
touches a Rust source, manifest or rustfmt config, so does that workspace's
rustfmt check (rustfmt only, never a build); an unknown change runs them all
and says so (#2308). If any fails, the run never queues: the failing steps'
lines are printed with what to run to fix them, the refusal is recorded in
the ledger, and gate.py exits PREFLIGHT_EXIT. Without the preflight, a lane
learned of a one-word docstring violation, an unparseable issue file or
rustfmt drift only after waiting for a ticket and running a full gate. A nested
gate and a --rerun ticket skip it, because their tree already passed it.
--skip-preflight skips it too, and the ledger records that it did.
$GATE_PREFLIGHT_COMMAND (a shell command) replaces the checks, for tests.
The preflight itself runs contained like a gate (#1370): the same per-gate
CPU cap (default 48 CPUs) and nice 10, through `_contained_command`, with
VALIDATE_MAX_CPUS/GOMAXPROCS capped the same way, so a lane's selected
checks before queueing cannot burn the host either. The command's --base
(`--base REF` or `--base=REF`, the last one winning) is parsed once, at the
start of the run: the touched set above reads it, the preflight gets it as
$VALIDATE_BASE, and the ledger records the same value with its start-resolved
shas. validate.py sets that variable for its own children, but nobody set it
for the preflight, so the name checkers judged whatever stale remote ref or
ambient value they found instead of the range the lane asked for. A command
with no --base clears the variable for the preflight, leaving the checkers
their own comparable candidate; a --base with no value refuses the start.

Mid-run change (#2311): at admission, just before the command starts, the
gate records HEAD and the working-tree hash (staged, unstaged and untracked,
the hash validate.py uses), and reads both again when the command ends. If
either moved, the run did not test the tree its row would name: the row's
verdict is `invalid` whatever the command's exit, its head_sha is the head the
run started on, both heads and both trees are recorded with the reason, the
gate's last output line says INVALID, and gate.py exits MIDRUN_CHANGE_EXIT
(the command's own non-zero exit is kept). Landing tooling never accepts an
invalid row; gate the final tree again. Every row records head_sha_at_start
and tree_at_start.

Admission hold (#1370 gate-hold-covers-local-preflight): an operator who
needs the host quiet (a CPU-measured reading, 2026-11-12 7:26-8:01 AM ET,
when preflight dagrun scopes still ran 7:43-7:54 inside the old
placeholder-exclusive hold) sets a first-class hold instead:

    scripts/gate.py hold --until 2026-11-12T13:01:00Z --reason "cpu reading"
    scripts/gate.py hold --release

--until also accepts a duration from now (`45m`, `2h`). The hold lives in
`hold.json` in the admission directory, beside the tickets it blocks.
While it is active a new gate waits before its preflight (not merely
before its ticket), or refuses at once with --no-wait-hold (exit 79);
--wait-timeout still bounds the wait (exit 75). A nested phase of a live
parent and every already-running gate are untouched. An expired hold is
reaped and ignored. `gate status` and bare `gate hold` show the hold with
its reason and end time. A hold file that is present but cannot be read
as a hold (empty, partial, malformed, or a read error that persists over
the re-reads) counts as a hold until released: the hold fails closed
(#1954, #2660). Version skew: a gate.py copy older than #1954 (a pinned
snapshot, another lane's checkout) reads such a file as no hold, so a hold
is only fail-closed for gates that run this code; likewise a waiter older
than #2660 leaves an unreadable runs/ record out of its count and can
grant past it. $GATE_HOLD_NOW (ISO 8601)
overrides the clock for tests.
"""
from __future__ import annotations

import argparse
import atexit
import dataclasses
import datetime as dt
import fcntl
import fnmatch
import gzip
import hashlib
import json
import math
import os
import platform
import re
import resource
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from collections import Counter
from collections.abc import Iterator
from pathlib import Path
from types import ModuleType
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

if sys.version_info >= (3, 11):
    import tomllib
else:  # Python 3.10: the tomli package provides the same API
    import tomli as tomllib

#: Admission state (`#2390 gate-admission-dir-out-of-tmp`): a per-user state directory, never
#: the host temp dir. $GATE_ADMISSION_DIR overrides it.
DEFAULT_DIR = Path("~/.local/state/agent-utils/gate-admission")
#: The old default. Until LEGACY_FALLBACK_UNTIL: while it is a real directory, gate.py keeps
#: using it (an older gate.py's tickets and runs live there) until `gate admission-dir --migrate`
#: moves it at a quiet moment; once it is free, gate.py leaves a symlink there to DEFAULT_DIR, so
#: an older gate.py and readers of the old default share the one admission domain (the same lock
#: file, the same queue).
LEGACY_DIR = Path("/tmp/dev-agent-utils-gate-admission")
LEGACY_FALLBACK_UNTIL = "2026-12-11"

#: Durable per-run ledger (#827): /tmp history dies with every cleanup, taking the
#: full-gate pass rate with it, so finished runs also append here, outside /tmp.
#: Override with $GATE_LEDGER or --ledger.
DEFAULT_LEDGER = Path("~/.local/state/agent-utils/gate-ledger.jsonl")

#: Host load1 at or above this for every sample of a run is a hot run
#: (#2747): 75% of 316 hardware threads, rounded to a whole load point.
HOT_LOAD1_THRESHOLD = 237.0

_FAILED_STEP = re.compile(r"\[([^\]]+)\] ✗ FAIL")
_PASSED_STEP = re.compile(r"\[([^\]]+)\] ✓ PASS")
#: A dagrun NO_RESULT step (#2207): never measured, so the run is
#: INCOMPLETE (exit 3), not a pass. Recorded apart from failed steps so a
#: `--rerun --selected` of exactly these steps is the obvious next move.
_INCOMPLETE_STEP = re.compile(r"\[([^\]]+)\] ◌ NO_RESULT")
_VERDICT = re.compile(r"(?:validate|dagrun): (OK|PARTIAL|FAILED|PASS|FAIL)\b")


def state_dir() -> Path:
    """Where admission state lives; pure, it never creates or moves anything (#2390).

    $GATE_ADMISSION_DIR when set; else the old host-temp directory while it is a real directory
    (not yet migrated); else DEFAULT_DIR."""
    configured = os.environ.get("GATE_ADMISSION_DIR")
    if configured:
        return Path(configured)
    if LEGACY_DIR.is_dir() and not LEGACY_DIR.is_symlink():
        return LEGACY_DIR
    return DEFAULT_DIR.expanduser()


def settle_admission_root(root: Path) -> Path:
    """The directory to keep admission state in, given `state_dir()`'s answer (#2390).

    For the new default it makes the directory and, when the old path is free, a symlink there to
    it, so an older gate.py (which opens the old path) and readers of the old default follow it
    into the same domain. If a real directory appeared at the old path first (an older gate.py
    made it just now), that directory is the admission directory instead: one domain either way.
    Any other root is returned unchanged."""
    if os.environ.get("GATE_ADMISSION_DIR") or root != DEFAULT_DIR.expanduser():
        return root
    root.mkdir(parents=True, exist_ok=True)
    try:
        LEGACY_DIR.symlink_to(root)
    except OSError:
        pass  # present already (our symlink, or a real directory), or no access to /tmp
    if LEGACY_DIR.is_dir() and not LEGACY_DIR.is_symlink():
        return LEGACY_DIR
    return root


#: Keep a failing gate's child registries when this is 1 (#1917).
KEEP_TEST_TMP_ENV = "AGENT_UTILS_KEEP_TEST_TMP"
_CHILD_REGISTRIES: list[Path] = []
_CHILD_REGISTRIES_FAILED = True


def _cleanup_child_registries() -> None:
    """Remove the scratch registries `_child_environment` made (#1917).

    A failed run keeps them only under AGENT_UTILS_KEEP_TEST_TMP=1, and
    says where; every other run removes them. Registered with atexit as
    a backstop; `main` finishes them explicitly with the verdict known.
    """
    registries = list(_CHILD_REGISTRIES)
    _CHILD_REGISTRIES.clear()
    if _CHILD_REGISTRIES_FAILED and os.environ.get(KEEP_TEST_TMP_ENV) == "1":
        for path in registries:
            print(
                f"gate: kept test temp tree at {path} ({KEEP_TEST_TMP_ENV}=1)",
                file=sys.stderr,
            )
        _finish_gate_tmp_root(keep=True)
        return
    for path in registries:
        shutil.rmtree(path, ignore_errors=True)
    _finish_gate_tmp_root(keep=False)


atexit.register(_cleanup_child_registries)

_PRIVATE_TMP_MODULE: ModuleType | None = None
_GATE_TMP_ROOT: Path | None = None
_GATE_TMP_ROOT_OWNED = False


_SIBLING_MODULES: dict[str, ModuleType] = {}


def _sibling_module(name: str) -> ModuleType:
    if name not in _SIBLING_MODULES:
        import importlib.util
        path = Path(__file__).with_name(f"{name}.py")
        spec = importlib.util.spec_from_file_location(f"agent_utils_{name}", path)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        _SIBLING_MODULES[name] = module
    return _SIBLING_MODULES[name]


def _private_tmp() -> ModuleType:
    """The sibling private temp root helper (scripts/private_tmp.py, #2383), loaded once."""
    global _PRIVATE_TMP_MODULE
    if _PRIVATE_TMP_MODULE is not None:
        return _PRIVATE_TMP_MODULE
    import importlib.util
    path = Path(__file__).with_name("private_tmp.py")
    spec = importlib.util.spec_from_file_location("agent_utils_private_tmp", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # dataclasses look their module up there
    spec.loader.exec_module(module)
    _PRIVATE_TMP_MODULE = module
    return module


def _gate_tmp_root() -> Path | None:
    """This gate's private temp root (`#2383 private-run-tmpdir`), made on first use.

    Every child gets TMPDIR/TMP/TEMP pointing at it (validate reuses it rather than making its
    own), and the gate's own scratch lives in it, so nothing of the run lands in the host temp
    dir. A root an outer run passed down is reused and left to its maker. None when the run
    opted out (AGENT_UTILS_PRIVATE_TMP=0) or no root could be made (said loudly). Removed with
    the gate's other scratch, by `_cleanup_child_registries`.
    """
    global _GATE_TMP_ROOT, _GATE_TMP_ROOT_OWNED
    if _GATE_TMP_ROOT is not None:
        return _GATE_TMP_ROOT
    module = _private_tmp()
    if not module.enabled():
        return None
    inherited: Path | None = module.inherited_root()
    if inherited is not None:
        _GATE_TMP_ROOT = inherited
        return inherited
    base: Path | None = None
    try:
        # Naming the base and sweeping it can fail the same way making
        # the root can -- a configured user with no home is an OSError
        # here -- and a gate shouldn't fall over its scratch location.
        base = module.base_dir()
        module.sweep_stale(base)
        root: Path = module.make_root(base)
    except OSError as error:
        where = f" under {base}" if base is not None else ""
        print(f"gate: warning: no private temp root{where} ({error}); children use the "
              "inherited TMPDIR", file=sys.stderr)
        return None
    _GATE_TMP_ROOT, _GATE_TMP_ROOT_OWNED = root, True
    print(f"gate: private temp root {root} (#2383; {module.SWITCH_ENV}=0 opts out)",
          file=sys.stderr, flush=True)
    return root


def _sweep_host_temp_roots() -> None:
    """At gate start, sweep the wrkslots steps' host-temp roots whose run is over (the #2383
    scoped exception, until #2415); private_tmp logs each root and the bytes. Best effort: a
    sweep problem never stops a gate."""
    module = _private_tmp()
    if not module.enabled():
        return
    try:
        module.sweep_host_temp()
    except OSError as error:
        print(f"gate: host-temp sweep skipped: {error}", file=sys.stderr)


def _finish_gate_tmp_root(*, keep: bool) -> None:
    """Remove the root this gate made (a kept one is named); a reused root is left alone."""
    global _GATE_TMP_ROOT, _GATE_TMP_ROOT_OWNED
    root, owned = _GATE_TMP_ROOT, _GATE_TMP_ROOT_OWNED
    _GATE_TMP_ROOT, _GATE_TMP_ROOT_OWNED = None, False
    if root is None or not owned:
        return
    if keep:
        print(f"gate: kept private temp root {root} ({KEEP_TEST_TMP_ENV}=1)", file=sys.stderr)
        return
    try:
        _private_tmp().remove_root(root)
    except Exception as error:  # noqa: BLE001 - a kept root is reported, never fatal
        print(f"gate: {error}", file=sys.stderr)


#: Interpreter switches a gate never takes from its launching shell (#3445).
#:
#: Each one changes what a child computes, prints or exits with, and none of
#: them is in the gate reason or the ledger, so travelling would make a
#: recorded run vary with the shell somebody happened to start it from.
#: ``PYTHONOPTIMIZE`` is the sharpest: it strips asserts and docstrings out of
#: the very code under test. ``PYTHONINSPECT`` can leave a finished script
#: waiting at a prompt and ``PYTHONSTARTUP`` runs the shell's code there,
#: ``PYTHONVERBOSE`` and its diagnostic neighbours drown the output a step is
#: judged by, ``PYTHONWARNINGS`` and
#: ``PYTHONDEVMODE`` decide whether a warning is a failure, the encoding,
#: hash-seed, safe-path, allocator, threading and integer-limit switches move
#: ordinary results, and ``PYTHONHTTPSVERIFY`` turns verification off for
#: anything that makes a request. Two of them aren't switches in the
#: ``--help-env`` sense and still belong here: ``PYTHONEXECUTABLE`` spoofs
#: ``sys.executable``, which hundreds of test files spawn, and the
#: ``_PYTHON_SYSCONFIGDATA_*`` pair with ``_PYTHON_HOST_PLATFORM`` replaces
#: the build config and platform the packaging steps read, which a native
#: gate has no cross-compile reason to keep. A caller who wants one sets
#: it inside the gated command, where the command itself shows it, or runs the steps
#: directly; a step that wants one sets it in its own command, which this
#: doesn't touch. The names are CPython's documented switches across the
#: builds this tree runs on, so a new one belongs here rather than in a shell.
#:
#: The family doesn't go whole, because the rest says where things live
#: rather than what they do. ``PYTHONPATH``, ``PYTHONHOME``,
#: ``PYTHONPLATLIBDIR``, ``PYTHONUSERBASE`` and ``PYTHONNOUSERSITE`` travel
#: beside ``PATH`` and ``VIRTUAL_ENV``: an installation can genuinely depend
#: on them, clearing ``PYTHONPATH`` generally would break a gated command
#: that imports from it on purpose, and a step that needs an exact import
#: path sets its own. (The #3445 controls cleared ``PYTHONPATH`` only for
#: that red.) ``PYTHONTZPATH`` is location data a host can genuinely need,
#: beside ``TZ`` and the locales, however badly a wrong value behaves.
#: ``PYTHONDONTWRITEBYTECODE`` and ``PYTHONPYCACHEPREFIX`` choose a cache --
#: a timestamp check isn't a strong validation, but it's the caller's cache
#: either way -- ``PYTHON_HISTORY`` names a file,
#: ``PYTHON_DISABLE_REMOTE_DEBUG`` only ever restricts, and ``PYTHON`` plus
#: tool-owned ``PYTHON_*`` names aren't interpreter switches at all. What
#: travels means a recorded run isn't hermetic, and nobody should read this
#: list as closing ambient influence generally: a ``sitecustomize.py`` on
#: ``PYTHONPATH`` still runs at child startup, by the same choice.
_AMBIENT_PYTHON_SWITCHES = (
    "PYTHONASYNCIODEBUG", "PYTHON_BASIC_REPL", "PYTHONBREAKPOINT", "PYTHONCASEOK",
    "PYTHONCOERCECLOCALE", "PYTHON_COLORS", "PYTHON_CONTEXT_AWARE_WARNINGS",
    "PYTHON_CPU_COUNT", "PYTHONDEBUG", "PYTHONDEVMODE", "PYTHONFAULTHANDLER",
    "PYTHON_FROZEN_MODULES", "PYTHON_GIL", "PYTHONHASHSEED", "PYTHONHTTPSVERIFY",
    "PYTHONINSPECT", "PYTHONINTMAXSTRDIGITS", "PYTHONIOENCODING", "PYTHON_JIT",
    "PYTHONLAZYIMPORTSALL", "PYTHONLEGACYWINDOWSTDIO", "PYTHONLEGACYWINDOWSFSENCODING",
    "PYTHONMALLOC", "PYTHONMALLOCSTATS", "PYTHONNODEBUGRANGES", "PYTHONOPTIMIZE",
    "PYTHON_PERF_JIT_SUPPORT", "PYTHONPERFSUPPORT", "PYTHONPROFILEIMPORTTIME",
    "PYTHONSAFEPATH", "PYTHONSTARTUP", "PYTHON_THREAD_INHERIT_CONTEXT",
    "PYTHONTRACEMALLOC", "PYTHONUTF8", "PYTHONVERBOSE", "PYTHONWARNDEFAULTENCODING",
    "PYTHONWARNINGS",
    # Not in --help-env, and each one moves a child's results all the same.
    "PYTHONDUMPREFS", "PYTHONDUMPREFSFILE", "PYTHONEXECUTABLE",
    "_PYTHON_HOST_PLATFORM", "_PYTHON_SUBPROCESS_USE_POSIX_SPAWN",
    "_PYTHON_SYSCONFIGDATA_NAME", "_PYTHON_SYSCONFIGDATA_PATH",
)


def _child_environment(**overrides: str) -> dict[str, str]:
    """Environment for the preflight and the admitted command (#1170).

    A per-host Rust-readers opt-in is for interactive calls on that host,
    not for validation children: a sandbox that lacks the soak launcher
    must never inherit it. Force the explicit opt-out, which the engine
    resolver ranks above the host file, and point the file variable at a
    name that does not exist under the gate scratch directory.

    Owner priority (#1180) is a property of this run's ticket, not of its
    children: $GATE_PRIORITY is stripped, so no child that starts its own
    gate inherits the tier by accident. A genuine nested exclusive phase
    re-derives it from the parent's ticket instead (see `run_admitted`).

    The children's Python is the gate's as well (#3445). This function is
    the only door for the preflight and the admitted command, so buffering
    and the interpreter switches beside it are settled here once: an
    inherited ``PYTHONUNBUFFERED`` that was unset, empty, ``0`` or anything
    else all become ``1``, and `_AMBIENT_PYTHON_SWITCHES` doesn't travel.
    Buffered output is what made three closed-pipe cases exit 120 in a gate
    launched without the variable while they passed in every shell that
    exported it, and a recorded run shouldn't depend on that accident --
    quite apart from a step's output reaching its log when the step writes
    it. The probes are repaired in their own right, so this isn't hiding
    them; it's the gate owning the environment it records.
    """

    env = {
        key: value
        for key, value in os.environ.items()
        if key not in ("GATE_PRIORITY", "GATE_PRIORITY_REASON", *_AMBIENT_PYTHON_SWITCHES)
    }
    # Tests must never resolve the live harness registry (#1499
    # tests-touch-live-registry): default agentctl to a per-child scratch
    # with auto-migrate off, unless the caller already chose a registry.
    # A scratch made here is tracked for removal when the gate ends
    # (#1917); a caller-chosen registry is left alone.
    # #2383: every child runs inside this gate's private temp root.
    tmp_root = _gate_tmp_root()
    if tmp_root is not None:
        tmp_env: dict[str, str] = _private_tmp().environment(tmp_root)
        env.update(tmp_env)
        # #2494: `python3` in every child starts this interpreter directly, never through a
        # launcher parent that could hang a step. A no-op where python3 is the interpreter. The
        # operator's own `python3 scripts/gate.py` launch, above this process, stays outside it.
        env = _private_tmp().direct_python_environment(env)
    if "AGENTCTL_REGISTRY" not in env:
        registry_base = Path(tempfile.mkdtemp(prefix="agent-utils-gate-agentctl-", dir=tmp_root))
        _CHILD_REGISTRIES.append(registry_base)
        env["AGENTCTL_REGISTRY"] = str(registry_base / "registry")
    env.setdefault("AGENTCTL_LAYOUT_AUTO_MIGRATE", "0")
    env.setdefault("AGENTCTL_TABS_DEFAULT_TIMER", "0")
    # The overrides name this run and its CPU share, so they land first and
    # the values the gate forces land over them. An override reaching for a
    # Python switch or the readers opt-in shouldn't reopen a door the
    # launching shell just lost.
    env.update({key: value for key, value in overrides.items()
                if key not in ("GATE_PRIORITY", "GATE_PRIORITY_REASON",
                               *_AMBIENT_PYTHON_SWITCHES)})
    return {
        **env,
        "WRKSLOTS_RUST_READERS": "0",
        "WRKSLOTS_RUST_READERS_FILE": str(state_dir() / "no-wrkslots-rust-readers"),
        "PYTHONUNBUFFERED": "1",
    }


#: Exit status for a start refused by a blackout window (#907).
BLACKOUT_EXIT = 78

#: A --rerun ticket may name at most this many `--selected` steps.
RERUN_MAX_STEPS = 4

#: The five cross differentials disabled by default (owner reply 346,
#: 2026-11-10; #1249 cross-differentials-robust). A queued exclusive phase
#: over only these steps, from a tree that predates the disable, is stale:
#: it must not run or stand ahead of an owner ticket. validate.py sets
#: this env var for a deliberate `--cross-differentials` phase, and the
#: ticket records it, so an opt-in phase is never stale.
CROSS_DIFFERENTIALS_OPT_IN_ENV = "AGENT_UTILS_CROSS_DIFFERENTIALS"
DISABLED_CROSS_DIFFERENTIAL_STEPS = frozenset({
    "cross.agentctl.differential-0",
    "cross.agentctl.differential-1",
    "cross.agentctl.differential-2",
    "cross.herdr-run.differential",
    "cross.agentctl.herdr-agent-differential",
})

#: The validation steps a top-level run passes before it may queue: checks of
#: the tree's content that fail identically on every run, so a failure can never
#: be load or luck, and finding it after a full gate wastes the gate.
PREFLIGHT_STEPS = (
    "repository.hygiene.client-names",
    "python.repository-infrastructure.package-contract",
)

#: Content checks the preflight adds only for a change that touches what they
#: read (#2308): the pinned-mb issue reader when `.minibeads/` changed, and the
#: rustfmt step (never a build) of each Rust workspace with a changed source,
#: manifest or rustfmt config. Both failed the same way on every run, yet each
#: was found only after a full gate (35 and 13 gate heads in one week).
PREFLIGHT_ISSUE_STEP = "repository.hygiene.issue-parse"
PREFLIGHT_FMT_STEPS = {
    "rs": "repository.format.rust",
    "vibe-talk": "vibe-talk.check.fmt",
}
#: A rustfmt config at the repository root applies to every workspace below it.
PREFLIGHT_ROOT_RUSTFMT = ("rustfmt.toml", ".rustfmt.toml")
#: The base the touched set is taken against when the command names none.
PREFLIGHT_DEFAULT_BASE = "github/main"
#: What to do about a refusal by each conditional step.
PREFLIGHT_FIX_HINTS = {
    PREFLIGHT_ISSUE_STEP: ("an issue file the pinned mb cannot parse: run "
                           "`python3 scripts/check_issue_parse.py` and fix the file it names "
                           "(top-level headings only Description, Design, Acceptance Criteria, "
                           "Notes; a title with an apostrophe needs YAML quoting)"),
    "repository.format.rust": "rustfmt drift in rs/: run `cargo fmt --all --manifest-path rs/Cargo.toml`",
    "vibe-talk.check.fmt": "rustfmt drift in vibe-talk/: run `cd vibe-talk && cargo fmt --all`",
}

#: Exit status for a run refused by the preflight (EX_DATAERR).
PREFLIGHT_EXIT = 65

#: Exit status for a run whose HEAD or working tree changed while its command
#: ran and whose command itself exited 0 (#2311): its row is `invalid`.
MIDRUN_CHANGE_EXIT = 66

DEFAULT_BLACKOUT_CONFIG = Path("~/.local/etc/agent-utils/gate.toml")

#: The host-wide slot cap lives in its own file, not in gate.toml: a checkout
#: older than this key refuses every start when gate.toml holds anything but
#: [[blackout]] tables, and every slot runs its own checkout's gate.py.
DEFAULT_SLOTS_CONFIG = Path("~/.local/etc/agent-utils/gate-slots.toml")


def slots_config_path() -> Path:
    return Path(os.environ.get("GATE_SLOTS_CONFIG") or DEFAULT_SLOTS_CONFIG).expanduser()


def host_slot_cap(path: Path | None = None) -> tuple[int | None, str | None]:
    """The host's slot cap and, when the file is unusable, why.

    No file means no cap. A file that cannot be read as `slots = N` with N a
    positive integer caps at 1: the file exists because someone wanted fewer
    concurrent gates, so a typo must not quietly restore the default.
    """

    path = slots_config_path() if path is None else path
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None, None
    except OSError as exc:
        return 1, f"gate slots config {path} is unreadable ({exc}); capping at 1"
    try:
        raw = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        return 1, f"gate slots config {path} is not TOML ({exc}); capping at 1"
    value = raw.get("slots")
    if (
        not set(raw) <= {"slots", "cpu_quota_cpus", "defer_unit_pattern", "defer_unit_exclude",
                         "defer_mode", "defer_observe_log", "owner_defers",
                         "defer_holds_dir", "defer_holds_root", "defer_quiet_command",
                         "defer_shared_holds_dir"}
        or isinstance(value, bool) or not isinstance(value, int) or value < 1
    ):
        return 1, f"gate slots config {path} must hold `slots = N` with N >= 1 (and optionally `cpu_quota_cpus = N`); capping at 1"
    return value, None


#: Default per-gate CPU quota in whole CPUs (#1254 gate-cpu-containment).
DEFAULT_CPU_QUOTA_CPUS = 48


def host_cpu_quota_cpus(path: Path | None = None) -> int:
    """This host's per-gate CPU quota in CPUs (#1254).

    `cpu_quota_cpus = N` in the gate-slots file sets it; $GATE_CPU_QUOTA_CPUS
    overrides it (tests, one-off runs); no setting means
    ``DEFAULT_CPU_QUOTA_CPUS``. An unusable value falls back to the default:
    containment must never silently disappear because of a typo. An explicit
    `path` is authoritative: the env override applies only to the default
    lookup, so a test naming its own file gets that file's value even inside
    a contained gate (which sets $GATE_CPU_QUOTA_CPUS for its children)."""
    if path is not None:
        try:
            raw_file = tomllib.loads(path.read_text(encoding="utf-8"))
            value = raw_file.get("cpu_quota_cpus")
            if isinstance(value, int) and not isinstance(value, bool) and value >= 1:
                return value
        except Exception:
            pass
        return DEFAULT_CPU_QUOTA_CPUS
    raw_env = os.environ.get("GATE_CPU_QUOTA_CPUS")
    if raw_env:
        try:
            value = int(raw_env)
            if value >= 1:
                return value
        except ValueError:
            pass
        print(f"gate: $GATE_CPU_QUOTA_CPUS={raw_env!r} is not a positive integer; "
              f"using the {DEFAULT_CPU_QUOTA_CPUS}-CPU default", flush=True)
        return DEFAULT_CPU_QUOTA_CPUS
    path = slots_config_path() if path is None else path
    try:
        raw = tomllib.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return DEFAULT_CPU_QUOTA_CPUS
    value = raw.get("cpu_quota_cpus")
    if isinstance(value, int) and not isinstance(value, bool) and value >= 1:
        return value
    return DEFAULT_CPU_QUOTA_CPUS


#: Niceness of every contained command, gates and preflight alike (#1370).
#: A scope cannot take Nice= (systemd-run rejects it for scopes), so the
#: command itself is niced inside the scope.
CONTAINMENT_NICE = 10


#: Makes systemd-run pass the contained command's arguments through byte for byte (#2316).
NO_EXPAND_ENVIRONMENT = "--expand-environment=no"

#: Whether each systemd-run executable accepts NO_EXPAND_ENVIRONMENT, asked once per process.
_NO_EXPAND_SUPPORTED: dict[str, bool] = {}


def _systemd_run_no_expand_args(systemd_run: str) -> list[str]:
    """``[NO_EXPAND_ENVIRONMENT]`` when ``systemd_run`` accepts it, else nothing.

    ``systemd-run --scope`` in newer systemd expands ``${NAME}`` anywhere in an
    argument, a whole-word ``$NAME`` and ``$$`` (to ``$``) in the command, from
    the caller's environment, so a gate or preflight command holding such text
    would run rewritten. systemd before 254 refuses the option, and its scopes
    never expanded, so there the command line stays as it was after one note.
    The probe (``--version`` after the option) needs no bus and starts no unit."""
    supported = _NO_EXPAND_SUPPORTED.get(systemd_run)
    if supported is None:
        try:
            probe = subprocess.run(
                [systemd_run, NO_EXPAND_ENVIRONMENT, "--version"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
                check=False,
            )
            supported = probe.returncode == 0
            if not supported:
                print(
                    f"gate: note: this systemd-run refuses {NO_EXPAND_ENVIRONMENT} (systemd "
                    "older than 254), so it is left out; scopes there do not expand ${...} "
                    "in arguments (#2316)",
                    flush=True,
                )
        except (OSError, subprocess.TimeoutExpired):
            # Not runnable: the scope launch itself fails and says so.
            supported = False
        _NO_EXPAND_SUPPORTED[systemd_run] = supported
    return [NO_EXPAND_ENVIRONMENT] if supported else []


def _contained_command(
    command: list[str], run_id: str, quota_cpus: int, slice_name: str | None = None
) -> tuple[list[str], bool]:
    """`command` wrapped in a systemd user scope capped at `quota_cpus`
    and running at nice CONTAINMENT_NICE.

    Returns (command, contained). Uncontained when the caller opted out
    ($GATE_CPU_CONTAINMENT=off) or no user systemd-run is available: the
    gate says which happened and runs either way, because a host without a
    user manager must not lose its gates (#1254). The nice still applies
    without a scope, via the `nice` binary when one is present."""
    if os.environ.get("GATE_CPU_CONTAINMENT") == "off":
        print("gate: CPU containment off ($GATE_CPU_CONTAINMENT=off)", flush=True)
        return command, False
    nice = shutil.which("nice")
    niced = [nice, "-n", str(CONTAINMENT_NICE), *command] if nice else command
    systemd_run = shutil.which("systemd-run")
    if systemd_run is None:
        print("gate: systemd-run not found; running without CPU containment (#1254)", flush=True)
        return niced, False
    unit = f"agent-utils-gate-{run_id}"
    wrapped = [
        systemd_run, "--user", "--scope", "--quiet", f"--unit={unit}",
        "-p", f"CPUQuota={quota_cpus * 100}%",
    ]
    if slice_name:
        # The operator named the slice (ci-hub policy): this gate's
        # scope lives under it; absent, it stays under the user slice.
        wrapped.append(f"--slice={slice_name}")
    # The command is the caller's (and $GATE_PREFLIGHT_COMMAND is shell text):
    # systemd-run must hand it over unexpanded.
    wrapped += [*_systemd_run_no_expand_args(systemd_run), "--", *niced]
    return wrapped, True


def _capped_environment(quota_cpus: int) -> dict[str, str]:
    """Child environment lowering scheduler widths to the gate's share.

    VALIDATE_MAX_CPUS sets dagrun's --max-cpus in validate.py; GOMAXPROCS
    caps esbuild's Go runtime (its --service page builds were a top host
    CPU user, #1254). A smaller caller value always wins."""
    overrides = {"GATE_CPU_QUOTA_CPUS": str(quota_cpus)}
    for name in ("VALIDATE_MAX_CPUS", "GOMAXPROCS"):
        raw = os.environ.get(name)
        try:
            current = int(raw) if raw else None
        except ValueError:
            current = None
        overrides[name] = str(min(current, quota_cpus) if current else quota_cpus)
    return overrides


#: The phase-priority switch (#1146) lives in its own per-host file for the
#: same reason as the slot cap: an older gate.py refuses a gate.toml holding
#: anything but [[blackout]] tables and caps at 1 on extra slots-file keys.
DEFAULT_PHASE_PRIORITY_CONFIG = Path("~/.local/etc/agent-utils/gate-phase-priority.toml")


def phase_priority_config_path() -> Path:
    return Path(
        os.environ.get("GATE_PHASE_PRIORITY_CONFIG") or DEFAULT_PHASE_PRIORITY_CONFIG
    ).expanduser()


def phase_priority() -> tuple[bool, str]:
    """Whether nested exclusive phases get the rerun ordering mark, and what
    decided it: (enabled, source). $GATE_PHASE_PRIORITY (1/0) is the test and
    override hook and wins; otherwise the per-host file decides; no file and
    no env means off. A malformed file means off and names itself in the
    source, so `queue --explain` can show it; it never refuses a gate. Every
    source that ends in "; off" is a problem the enqueue warns about."""

    raw = os.environ.get("GATE_PHASE_PRIORITY")
    if raw is not None:
        value = raw.strip().lower()
        if value in ("1", "true", "yes", "on"):
            return True, f"env GATE_PHASE_PRIORITY={raw}"
        if value in ("0", "false", "no", "off", ""):
            return False, f"env GATE_PHASE_PRIORITY={raw} (override off)"
        return False, f"env GATE_PHASE_PRIORITY={raw!r} is not 1/0; off"
    path = phase_priority_config_path()
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return False, f"default off: no host file {path}"
    except OSError as exc:
        return False, f"host file {path} is unreadable ({exc}); off"
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        return False, f"host file {path} is not TOML ({exc}); off"
    value = parsed.get("phase_priority")
    if set(parsed) != {"phase_priority"} or not isinstance(value, bool):
        return False, f"host file {path} must hold only `phase_priority = true/false`; off"
    if value:
        return True, f"host file {path}"
    return False, f"host file {path} says phase_priority = false"


def blackout_config_path(explicit: str | None = None) -> Path:
    return Path(
        explicit
        or os.environ.get("GATE_BLACKOUT_CONFIG")
        or DEFAULT_BLACKOUT_CONFIG
    ).expanduser()


class BlackoutConfigError(RuntimeError):
    """The blackout config exists but cannot be used as written."""


@dataclasses.dataclass(frozen=True)
class BlackoutWindow:
    """One daily no-start window in its own time zone; end may pass midnight."""

    start: dt.time
    end: dt.time
    tz: ZoneInfo
    reason: str = ""

    def active_at(self, instant: dt.datetime) -> bool:
        local = instant.astimezone(self.tz).time()
        if self.start < self.end:
            return self.start <= local < self.end
        return local >= self.start or local < self.end

    def next_start_after(self, instant: dt.datetime) -> dt.datetime:
        """The first moment at or after ``instant`` when a start is allowed."""

        if not self.active_at(instant):
            return instant
        local = instant.astimezone(self.tz)
        end_date = local.date()
        if self.start >= self.end and local.time() >= self.start:
            end_date += dt.timedelta(days=1)
        return dt.datetime.combine(end_date, self.end, tzinfo=self.tz)

    def describe(self) -> str:
        return (
            f"{self.start:%H:%M}-{self.end:%H:%M} {self.tz}"
            + (f" ({self.reason})" if self.reason else "")
        )


def _parse_hhmm(value: object, path: Path, field: str) -> dt.time:
    if not isinstance(value, str) or not re.fullmatch(r"([01]\d|2[0-3]):[0-5]\d", value):
        raise BlackoutConfigError(
            f"gate blackout config {path}: {field} must be an \"HH:MM\" time, not {value!r}"
        )
    return dt.time(int(value[:2]), int(value[3:]))


def load_blackout_windows(explicit: str | None = None) -> tuple[BlackoutWindow, ...]:
    """The configured windows; no file means no blackout, a bad file is an error."""

    path = blackout_config_path(explicit)
    if not path.is_file():
        return ()
    try:
        raw = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise BlackoutConfigError(f"gate blackout config {path} is unreadable: {exc}") from exc
    if not isinstance(raw, dict) or set(raw) - {"blackout"}:
        raise BlackoutConfigError(
            f"gate blackout config {path}: only [[blackout]] tables are allowed"
        )
    entries = raw.get("blackout", [])
    if not isinstance(entries, list):
        raise BlackoutConfigError(f"gate blackout config {path}: blackout must be a list of tables")
    windows: list[BlackoutWindow] = []
    for index, entry in enumerate(entries):
        label = f"blackout #{index + 1}"
        if not isinstance(entry, dict) or not set(entry) <= {"start", "end", "timezone", "reason"}:
            raise BlackoutConfigError(
                f"gate blackout config {path}: {label} may only set start, end, timezone, reason"
            )
        start = _parse_hhmm(entry.get("start"), path, f"{label} start")
        end = _parse_hhmm(entry.get("end"), path, f"{label} end")
        if start == end:
            raise BlackoutConfigError(
                f"gate blackout config {path}: {label} start and end are equal ({start:%H:%M})"
            )
        tz_name = entry.get("timezone")
        if not isinstance(tz_name, str) or not tz_name:
            raise BlackoutConfigError(
                f"gate blackout config {path}: {label} timezone must name a zone"
            )
        try:
            tz = ZoneInfo(tz_name)
        except (ZoneInfoNotFoundError, ValueError) as exc:
            raise BlackoutConfigError(
                f"gate blackout config {path}: {label} timezone {tz_name!r} is unknown"
            ) from exc
        reason = entry.get("reason", "")
        if not isinstance(reason, str):
            raise BlackoutConfigError(
                f"gate blackout config {path}: {label} reason must be a string"
            )
        windows.append(BlackoutWindow(start, end, tz, reason))
    return tuple(windows)


def blackout_now() -> dt.datetime:
    """Now, or the $GATE_BLACKOUT_NOW test override (ISO 8601)."""

    raw = os.environ.get("GATE_BLACKOUT_NOW")
    if not raw:
        return dt.datetime.now(dt.timezone.utc)
    try:
        parsed = dt.datetime.fromisoformat(raw.replace("Z", "+00:00"))
    except ValueError as exc:
        raise BlackoutConfigError(f"GATE_BLACKOUT_NOW is not an ISO 8601 time: {raw!r}") from exc
    if parsed.tzinfo is None:
        raise BlackoutConfigError(f"GATE_BLACKOUT_NOW must carry a time zone: {raw!r}")
    return parsed


def active_blackout(
    windows: tuple[BlackoutWindow, ...], instant: dt.datetime
) -> BlackoutWindow | None:
    return next((window for window in windows if window.active_at(instant)), None)


# Admission state files (#1954 gate-admission-ticket-partial-read). Queue
# tickets, run records, deferred notes and the hold are JSON files that other
# processes read while gates write them. A writer publishes each one whole:
# it writes a temporary file in the same directory, flushes it to disk and
# renames it over the final name, so a reader sees the old file, the new one
# or none, never a partial body. A temporary name starts with "." and ends in
# ".tmp" (".<name>.<pid>.<token>.tmp"), so it never matches a "*.json"
# listing or a reader that skips dot names; one left by a killed writer is
# removed under the admission lock once its process is gone.
#
# Every writer of these files, whatever its version, writes them while it
# holds admission.lock, so a reader holding the lock never meets a write in
# progress: an empty or unparseable file it finds is an interrupted write
# that will never finish. A reader without the lock can meet a write in
# progress from a writer that writes in place (gate.py runs from the tree
# under test, so another lane's gate.py can be any version). It re-reads an
# empty or partial body until the body parses or the file is gone, at most
# ADMISSION_SETTLE_READS times, and otherwise leaves the file out of this
# pass with a note; the next poll reads it again.

#: Re-reads of an empty or partial state file by a reader without the
#: admission lock, and the pause between them (#1954). Leaving a file out of
#: one pass is never a verdict: every such reader polls again.
ADMISSION_SETTLE_READS = 40
ADMISSION_SETTLE_PAUSE_S = 0.025

_STATE_TEMP = re.compile(r"^\..+\.([0-9]+)\.[0-9a-f]{8}\.tmp$")

#: Why read_state_json found a body torn: what an interrupted write leaves.
#: Only these are ever removed as interrupted writes (#1954); a file that
#: could not be read (EMFILE, EIO, EACCES ...) or is whole JSON of another
#: shape is kept.
STATE_EMPTY = "empty"
STATE_PARTIAL = "partial or malformed JSON"


def _settle_pause() -> None:
    """The pause between re-reads of an unsettled state file."""

    time.sleep(ADMISSION_SETTLE_PAUSE_S)


def _write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    while view:
        view = view[os.write(fd, view):]


def write_state_atomic(path: Path, data: str | bytes, *, durable_dir: bool = False) -> None:
    """Publish `data` at `path` whole (#1954): written to a temporary file
    beside it, flushed to disk, then renamed over `path`. With `durable_dir`
    the directory is flushed too, so the new name survives a crash of the
    host. On any failure the temporary file is removed and `path` keeps its
    previous contents."""

    body = data.encode() if isinstance(data, str) else data
    tmp = path.with_name(f".{path.name}.{os.getpid()}.{uuid.uuid4().hex[:8]}.tmp")
    try:
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o666)
        try:
            _write_all(fd, body)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, path)
    except BaseException:
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass
        raise
    if durable_dir:
        try:
            dir_fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        except OSError:
            return
        try:
            os.fsync(dir_fd)
        except OSError:
            pass  # a file system that cannot flush a directory; the rename is done
        finally:
            os.close(dir_fd)


def read_state_json(path: Path, *, settle: bool) -> tuple[dict[str, object] | None, str | None]:
    """One JSON-object state file (#1954): (data, None) when it is whole;
    (None, None) when it is absent, including a file that vanishes while it
    is read; (None, why) when it cannot be used. With `settle` (a reader
    without the admission lock), an empty or partial body or a read error
    (out of descriptors, EIO) is re-read until it parses or the file is
    gone, at most ADMISSION_SETTLE_READS times."""

    why = STATE_EMPTY
    for attempt in range(ADMISSION_SETTLE_READS if settle else 1):
        if attempt:
            _settle_pause()
        try:
            raw = path.read_bytes()
        except FileNotFoundError:
            return None, None
        except OSError as exc:
            why = f"unreadable ({exc.strerror or exc})"
            continue
        if not raw.strip():
            why = STATE_EMPTY
            continue
        try:
            data = json.loads(raw)
        except (ValueError, RecursionError):
            why = STATE_PARTIAL
            continue
        if isinstance(data, dict):
            return data, None
        return None, "not a JSON object"
    return None, why


_STATE_NOTES: set[str] = set()


def _state_note(path: Path, why: str, action: str, issue: str = "#1954") -> None:
    """Say once per process what was done with an unusable state file."""

    note = f"gate: note: {action} {path}: {why} ({issue})"
    if note not in _STATE_NOTES:
        _STATE_NOTES.add(note)
        print(note, file=sys.stderr, flush=True)


def _reap_state_temps(directory: Path) -> None:
    """Remove temporary state files whose writer process is gone (#1954).
    The caller holds the admission lock."""

    try:
        candidates = list(directory.glob(".*.tmp"))
    except OSError:
        return
    for path in candidates:
        match = _STATE_TEMP.match(path.name)
        if match is None:
            continue
        try:
            os.kill(int(match.group(1)), 0)
            continue
        except ProcessLookupError:
            pass
        except (OSError, ValueError, OverflowError):
            continue  # exists under another user, or not a pid at all: keep it
        path.unlink(missing_ok=True)


#: Exit status for a start refused by an admission hold (#1370).
HOLD_EXIT = 79
#: What an unusable runs/ record does to admission, and how it clears (#2660).
UNUSABLE_RUN_EFFECT = "every grant is refused while this run record cannot be read"
UNUSABLE_RUN_CLEAR = "it clears when the record reads again; remove it once no gate owns it"
#: How an operator lifts a hold, including one whose file cannot be used.
HOLD_RELEASE_COMMAND = "gate.py hold --release"


class HoldError(RuntimeError):
    """A hold time or $GATE_HOLD_NOW value cannot be used as written."""


def hold_path() -> Path:
    return state_dir() / "hold.json"


def hold_now() -> float:
    """Now as a unix time, or the $GATE_HOLD_NOW test override (ISO 8601)."""

    raw = os.environ.get("GATE_HOLD_NOW")
    if not raw:
        return time.time()
    try:
        parsed = dt.datetime.fromisoformat(raw.replace("Z", "+00:00"))
    except ValueError as exc:
        raise HoldError(f"GATE_HOLD_NOW is not an ISO 8601 time: {raw!r}") from exc
    if parsed.tzinfo is None:
        raise HoldError(f"GATE_HOLD_NOW must carry a time zone: {raw!r}")
    return parsed.timestamp()


def parse_hold_until(text: str, now: float | None = None) -> float:
    """An --until value as a unix time: an ISO 8601 time (a naive time is
    UTC), or a duration from now such as `45m`, `2h`, `30s`, `1d`."""

    now = hold_now() if now is None else now
    match = re.fullmatch(r"\+?(\d+(?:\.\d+)?)([smhd])", text.strip())
    if match:
        scale = {"s": 1, "m": 60, "h": 3600, "d": 86400}[match.group(2)]
        return now + float(match.group(1)) * scale
    try:
        parsed = dt.datetime.fromisoformat(text.strip().replace("Z", "+00:00"))
    except ValueError as exc:
        raise HoldError(
            f"--until {text!r} is neither an ISO 8601 time nor a duration like 45m/2h"
        ) from exc
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.timestamp()


def _read_hold(settle: bool = True) -> dict[str, object] | None:
    """The hold, or None only when there is no hold file. Read without the
    admission lock unless `settle` is False: a hold file caught mid-write is
    re-read until it is whole (#1954). A hold file that is present but
    cannot be used (empty, partial or malformed, unreadable, or without a
    finite "until") counts as a hold with no end until it is released: an
    admission hold fails closed."""

    path = hold_path()
    data, why = read_state_json(path, settle=settle)
    if data is None and why is None:
        return None
    raw_until = data.get("until") if data is not None else None
    until: float | None = None
    if isinstance(raw_until, (int, float)) and not isinstance(raw_until, bool):
        try:
            until = float(raw_until)  # an integer past float range raises
        except OverflowError:
            until = None
        if until is not None and not math.isfinite(until):
            until = None
    if data is None or until is None:
        why = why or 'no finite "until"'
        _state_note(path, why, f"counted as a hold until released ({HOLD_RELEASE_COMMAND}):")
        return {"until": math.inf, "reason": f"unusable hold file {path}: {why}",
                "set_at": None, "unusable": why}
    reason = data.get("reason")
    return {"until": until, "reason": reason if isinstance(reason, str) else "",
            "set_at": data.get("set_at")}


def _hold_until(hold: dict[str, object]) -> float:
    until = hold.get("until")
    return float(until) if isinstance(until, (int, float)) and not isinstance(until, bool) else 0.0


def active_hold(now: float | None = None) -> dict[str, object] | None:
    """The live hold, or None: no hold file, or an expired hold (reaped
    here, so an expired hold is simply ignored). A hold file that cannot be
    used is a live hold until released (#1954: fail closed)."""

    hold = _read_hold()
    if hold is None:
        return None
    if _hold_until(hold) <= (hold_now() if now is None else now):
        # Reap under the admission lock, re-reading first, so a hold set in
        # the meantime is never deleted as if it were the expired one.
        try:
            with (state_dir() / "admission.lock").open("a+") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                try:
                    fresh = _read_hold(settle=False)
                    if fresh is not None and _hold_until(fresh) <= (
                            hold_now() if now is None else now):
                        hold_path().unlink(missing_ok=True)
                finally:
                    fcntl.flock(lock, fcntl.LOCK_UN)
        except OSError:
            pass
        return None
    return hold


def _hold_text(hold: dict[str, object]) -> str:
    until = _hold_until(hold)
    if not math.isfinite(until):
        return f"until released with `{HOLD_RELEASE_COMMAND}` ({hold['reason']})"
    return f"until {_utc(until)} ({hold['reason']})"


def set_hold(until: float, reason: str) -> None:
    root = settle_admission_root(state_dir())
    root.mkdir(parents=True, exist_ok=True)
    payload = json.dumps({"until": until, "reason": reason, "set_at": hold_now()})
    with (root / "admission.lock").open("a+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            write_state_atomic(root / "hold.json", payload, durable_dir=True)
        finally:
            fcntl.flock(lock, fcntl.LOCK_UN)


def clear_hold() -> bool:
    existed = hold_path().exists()
    hold_path().unlink(missing_ok=True)
    return existed


def _wait_for_hold(args: argparse.Namespace) -> int | None:
    """None to proceed, or the exit status to return: wait out an active
    hold before the preflight, or refuse it (--no-wait-hold)."""

    hold = active_hold()
    if hold is None:
        return None
    if getattr(args, "no_wait_hold", False):
        lifts = (" (an unusable hold file has no end)" if hold.get("unusable")
                 else " or wait for it to expire")
        print(f"gate: admission hold active {_hold_text(hold)}; refusing "
              f"(--no-wait-hold). Release it with `{HOLD_RELEASE_COMMAND}`{lifts}",
              flush=True)
        return HOLD_EXIT
    print(f"gate: admission hold active {_hold_text(hold)}; waiting before "
          "the preflight (--no-wait-hold refuses instead)", flush=True)
    waited_from = time.monotonic()
    while active_hold() is not None:
        if args.wait_timeout and time.monotonic() - waited_from > args.wait_timeout:
            print(f"gate: gave up after {time.monotonic() - waited_from:.0f}s "
                  "waiting for the admission hold to lift", flush=True)
            return 75
        time.sleep(0.25)
    print("gate: admission hold lifted; proceeding", flush=True)
    return None


def _live_admission_entries(root: Path) -> list[str]:
    """Queue, run and deferred files under `root` whose recorded process is still alive."""
    live: list[str] = []
    for folder in ("queue", "runs", "deferred"):
        for path in sorted((root / folder).glob("*.json")):
            data = Admission._read(path)
            if data is not None and _alive(data.get("pid")):
                live.append(f"{folder}/{path.name} (pid {data.get('pid')})")
    return live


def _lock_holders(lock: Path, proc: Path = Path("/proc")) -> list[int]:
    """This user's processes, other than this one, with a descriptor open on `lock`."""
    try:
        target = os.stat(lock)
    except OSError:
        return []
    holders: list[int] = []
    me, uid = os.getpid(), os.getuid()
    for entry in proc.iterdir():
        if not entry.name.isdigit() or int(entry.name) == me:
            continue
        try:
            if entry.stat().st_uid != uid:
                continue
            descriptors = list((entry / "fd").iterdir())
        except OSError:
            continue
        for descriptor in descriptors:
            try:
                info = os.stat(descriptor)
            except OSError:
                continue
            if (info.st_dev, info.st_ino) == (target.st_dev, target.st_ino):
                holders.append(int(entry.name))
                break
    return holders


def migrate_admission_dir(legacy: Path, new: Path, proc: Path = Path("/proc")) -> int:
    """Move the old admission directory to `new` and leave a symlink at its path (#2390).

    Run by an operator at a quiet moment, never by a gate. It refuses (exit 1, nothing moved)
    unless both admission locks are free, no queued, running or deferred entry is live, and no
    other process of this user has the old lock file open (an older gate.py keeps it open for
    its whole run). hold.json is copied when `new` has none; history.jsonl is appended to `new`'s.
    If another process recreates the old path in the instant between the rename and the
    symlink, that directory stays the admission directory and the migration says so (exit 1)."""
    new.mkdir(parents=True, exist_ok=True)
    old_lock_path = legacy / "admission.lock"
    with old_lock_path.open("a+") as old_lock, (new / "admission.lock").open("a+") as new_lock:
        for handle, where in ((old_lock, legacy), (new_lock, new)):
            try:
                fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                print(f"gate: admission-dir: {where}/admission.lock is held; a gate is admitting. "
                      "Run again when no gate is queued or running.", file=sys.stderr)
                return 1
        live = _live_admission_entries(legacy)
        if live:
            print("gate: admission-dir: not idle; live entries in the old directory: "
                  + ", ".join(live), file=sys.stderr)
            return 1
        holders = _lock_holders(old_lock_path, proc)
        if holders:
            print("gate: admission-dir: not idle; processes hold the old lock open (an older "
                  f"gate.py?): {', '.join(map(str, holders))}", file=sys.stderr)
            return 1
        if (legacy / "hold.json").is_file() and not (new / "hold.json").exists():
            # Published whole (#1954): hold readers do not take the lock.
            write_state_atomic(new / "hold.json", (legacy / "hold.json").read_bytes(),
                               durable_dir=True)
        if (legacy / "history.jsonl").is_file():
            with (legacy / "history.jsonl").open("rb") as source, \
                    (new / "history.jsonl").open("ab") as sink:
                shutil.copyfileobj(source, sink)
        for folder in ("queue", "runs", "deferred"):
            (new / folder).mkdir(exist_ok=True)
        moved = legacy.with_name(f"{legacy.name}.moved-{int(time.time())}")
        os.rename(legacy, moved)
        try:
            legacy.symlink_to(new)
        except FileExistsError:
            print(f"gate: admission-dir: {legacy} was recreated by another process during the "
                  f"move; it stays the admission directory. The copy in {new} is unused; run "
                  "again at a quiet moment.", file=sys.stderr)
            return 1
    shutil.rmtree(moved, ignore_errors=True)
    print(f"gate: admission-dir: moved {legacy} to {new}; {legacy} is now a symlink to it "
          f"(the fallback ends {LEGACY_FALLBACK_UNTIL})")
    return 0


def run_admission_dir(argv: list[str]) -> int:
    """`gate admission-dir [--migrate]` (#2390): where admission state lives, and the move."""
    parser = argparse.ArgumentParser(
        prog="gate admission-dir",
        description=(
            "Show where gate admission state lives, or move it out of the host temp dir. "
            f"The default is {DEFAULT_DIR}; while the old {LEGACY_DIR} is a real directory, "
            "gates keep using it. --migrate moves it and leaves a symlink at the old path, so "
            "an older gate.py and readers of the old default share the one admission domain. "
            "Run --migrate only at a quiet moment: it refuses unless no gate is queued, "
            "running or deferred and no process holds the old lock open. $GATE_ADMISSION_DIR, "
            f"when set, overrides both. The old-path fallback ends {LEGACY_FALLBACK_UNTIL}."
        ),
    )
    parser.add_argument("--migrate", action="store_true",
                        help="move the old directory to the default and leave a symlink")
    args = parser.parse_args(argv)
    configured = os.environ.get("GATE_ADMISSION_DIR")
    new = DEFAULT_DIR.expanduser()
    if LEGACY_DIR.is_symlink():
        legacy_state = f"symlink to {os.readlink(LEGACY_DIR)}"
    elif LEGACY_DIR.is_dir():
        legacy_state = "real directory (not migrated)"
    else:
        legacy_state = "absent"
    print(f"gate: admission dir in use: {state_dir()}"
          + (" ($GATE_ADMISSION_DIR)" if configured else ""))
    print(f"gate: default {new} ({'exists' if new.is_dir() else 'absent'}); "
          f"old path {LEGACY_DIR}: {legacy_state}")
    if not args.migrate:
        return 0
    if configured:
        print("gate: admission-dir: $GATE_ADMISSION_DIR is set; nothing to migrate",
              file=sys.stderr)
        return 2
    if LEGACY_DIR.is_symlink() or not LEGACY_DIR.is_dir():
        print("gate: admission-dir: nothing to migrate")
        return 0
    return migrate_admission_dir(LEGACY_DIR, new)


def run_hold(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="gate hold",
        description=(
            "Set, release, or show the admission hold (#1370): while a hold "
            "is active, a new gate waits before its local preflight (or "
            "refuses with --no-wait-hold, exit 79); running gates and a "
            "nested phase of a live parent are untouched. An expired hold "
            "is ignored. `gate status` shows the same hold."),
        epilog=(
            "Examples:\n"
            "  scripts/gate.py hold --until 2026-11-12T13:01:00Z --reason \"cpu reading\"\n"
            "  scripts/gate.py hold --until 45m --reason \"cpu reading\"\n"
            "  scripts/gate.py hold --release\n"
            "  scripts/gate.py hold            # show the current hold"),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--until", default=None,
                        help="when the hold ends: an ISO 8601 time (a naive time is UTC) "
                             "or a duration from now such as 45m, 2h, 30s, 1d")
    parser.add_argument("--reason", default=None,
                        help="why the host must stay quiet; required with --until, "
                             "recorded in the hold and printed by `gate status`")
    parser.add_argument("--release", action="store_true",
                        help="lift the hold now, whatever its end time")
    args = parser.parse_args(argv)
    if args.release and args.until is not None:
        parser.error("--release takes no --until")
    try:
        if args.release:
            print("gate hold: released" if clear_hold() else "gate hold: no hold to release")
            return 0
        if args.until is None:
            hold = active_hold()
            print(f"gate hold: active {_hold_text(hold)}" if hold else "gate hold: no admission hold")
            return 0
        reason = (args.reason or "").strip()
        if not reason:
            parser.error("--until needs --reason \"why the host must stay quiet\"")
        until = parse_hold_until(args.until)
        set_hold(until, reason)
        hold = {"until": until, "reason": reason}
        if active_hold() is None:
            print(f"gate hold: set {_hold_text(hold)}, already expired; no gate will wait")
        else:
            print(f"gate hold: active {_hold_text(hold)}; new gates wait before "
                  "their preflight (release with `gate.py hold --release`)")
        return 0
    except HoldError as exc:
        print(f"gate: {exc}", flush=True)
        return 2


def ledger_path(explicit: str | None = None) -> Path:
    return Path(explicit or os.environ.get("GATE_LEDGER") or DEFAULT_LEDGER).expanduser()


#: Per-gate step-log directories (#2078 gate-step-logs-kept): outside
#: every worktree, one directory per gate run, bounded retention.
DEFAULT_GATE_LOG_ROOT = Path("~/.local/state/agent-utils/gate-logs")
GATE_LOG_KEEP = 20


def gate_log_root() -> Path:
    return Path(os.environ.get("GATE_LOG_ROOT") or DEFAULT_GATE_LOG_ROOT).expanduser()


def gate_journal_root() -> Path:
    """Where pruned runs' journals live on: $GATE_JOURNAL_ROOT, else
    gate-journals beside the log root, so anything that redirects the
    log root redirects this too. One gzipped journal per run, in a
    directory of its own."""
    configured = os.environ.get("GATE_JOURNAL_ROOT")
    if configured:
        return Path(configured).expanduser()
    return gate_log_root().parent / "gate-journals"


def gate_profile_dir(explicit_ledger: str | None = None) -> Path:
    """The durable dagrun profile store for gates: profiles/ beside the
    ledger, so a redirected ledger (a test, another host's state)
    redirects the store with it."""
    return ledger_path(explicit_ledger).parent / "profiles"


#: A profile choice a caller already made, visible without parsing the
#: command: an explicit store, or profiling turned off.
_PROFILE_CHOICE = re.compile(r"(?<![\w-])--(?:perf-dir|no-profile)(?=$|[=\s])")


def _profile_environment(command: list[str], explicit_ledger: str | None = None) -> dict[str, str]:
    """$DAGRUN_PROFILE_DIR for the admitted command, or nothing.

    Dagrun's own default is ./.dagrun/profiles, so gate profiles
    fragmented across worktrees and died with them, and the learned
    estimates never saw most of the history. A caller who already set
    the variable, or whose command (or $VALIDATE_DAGRUN_FLAGS /
    $BOX_FLAGS, which validate.py forwards to dagrun) names --perf-dir
    or --no-profile, keeps that choice: this only supplies the default
    nobody stated. Dagrun drops the variable from its steps, so a test
    a gate runs cannot write or read this store by inheritance."""
    if os.environ.get("DAGRUN_PROFILE_DIR"):
        return {}
    forwarded = os.environ.get("VALIDATE_DAGRUN_FLAGS") or os.environ.get("BOX_FLAGS", "")
    if _PROFILE_CHOICE.search(" ".join([*command, forwarded])):
        return {}
    return {"DAGRUN_PROFILE_DIR": str(gate_profile_dir(explicit_ledger))}


def gate_log_dir(run_id: str) -> Path:
    """This gate's step-log directory, passed to dagrun as
    $DAGRUN_LOG_DIR (its evidence is opt-in on exactly that variable)
    and recorded as the ledger row's log_path so a red gate can be
    diagnosed after the fact.

    The directory is deliberately NOT created here: dagrun's
    RunEvidence creates it itself (mode 0700) and refuses a
    pre-existing caller directory, so a gate that mkdir'd it first
    silently got no step logs at all (found 2026-11-23: every kept
    directory since #2078 was empty). Only the root is ensured."""
    gate_log_root().mkdir(parents=True, exist_ok=True)
    return gate_log_root() / run_id


def archive_gate_journal(log_dir: Path) -> bool:
    """Archive one run's whole journal before its logs go, or say why not.

    The journal is the only per-step record a green run leaves — red
    evidence keeps failed steps only — so pruning it with the logs
    threw away the history sizing work reads. The copy is gzipped with
    no timestamp and published by rename, so archiving the same run
    again lands the same bytes and a concurrent prune never sees a
    partial file. True when there is nothing to keep or the archive
    landed; False, with a printed warning, when the journal exists and
    could not be read or written, and the caller then keeps the whole
    directory rather than deleting the only copy."""
    opened = _open_source(log_dir / "journal.jsonl")
    if opened == "absent":
        return True
    if isinstance(opened, str):
        print(f"gate: warning: journal in {log_dir} is {opened}; the directory stays "
              "until it can be archived", flush=True)
        return False
    fd, size = opened
    root = gate_journal_root()
    tmp: Path | None = None
    try:
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        handle = tempfile.NamedTemporaryFile(
            dir=root, prefix=f".{log_dir.name}.", suffix=".tmp", delete=False)
        tmp = Path(handle.name)
        with handle:
            with gzip.GzipFile(filename="", mode="wb", fileobj=handle, mtime=0) as archive:
                offset = 0
                while offset < size:
                    chunk = os.pread(fd, min(1 << 20, size - offset), offset)
                    if not chunk:
                        raise OSError(f"journal shrank to {offset} of {size} bytes while reading")
                    archive.write(chunk)
                    offset += len(chunk)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp, root / f"{log_dir.name}.jsonl.gz")
        tmp = None
        return True
    except OSError as exc:
        print(f"gate: warning: journal in {log_dir} could not be archived to {root} "
              f"({exc}); the directory stays until it can be", flush=True)
        return False
    finally:
        os.close(fd)
        if tmp is not None:
            tmp.unlink(missing_ok=True)


def prune_gate_logs(keep: int | None = None) -> int:
    """Bounded retention (#2078): keep the newest `keep` gate log
    directories (by modification time), remove the rest. $GATE_LOG_KEEP
    overrides; an unusable value keeps the default. Each directory's
    journal is archived first (see `archive_gate_journal`); one that
    cannot be archived is kept, so retention can overrun its bound but
    never loses a journal silently. Best effort: a prune failure never
    changes a gate's result."""
    if keep is None:
        raw = os.environ.get("GATE_LOG_KEEP")
        try:
            keep = int(raw) if raw else GATE_LOG_KEEP
        except ValueError:
            keep = GATE_LOG_KEEP
    root = gate_log_root()
    dirs: list[tuple[float, Path]] = []
    try:
        children = list(root.iterdir())
    except OSError:
        return 0
    for child in children:
        try:
            st = child.lstat()
        except OSError:
            continue
        # Real directories only: a symlink in the root is not a run this
        # gate made, and neither archiving nor removing may follow it.
        if stat.S_ISDIR(st.st_mode):
            dirs.append((st.st_mtime, child))
    dirs.sort(key=lambda entry: entry[0], reverse=True)
    removed = 0
    for _mtime, stale in dirs[max(keep, 0):]:
        if not archive_gate_journal(stale):
            continue
        try:
            shutil.rmtree(stale)
        except FileNotFoundError:
            continue  # a concurrent gate's prune got there first
        except OSError as exc:
            print(f"gate: warning: archived log directory {stale} could not be removed "
                  f"({exc})", flush=True)
            continue
        removed += 1
    # #3147: validate evidence beside the logs, on the same bound. The
    # spool entry keeps the plan inline, so pruning records here doesn't
    # lose what the run selected.
    try:
        evidence = sorted(
            (d for d in (root.parent / "gate-evidence").iterdir() if d.is_dir()),
            key=lambda d: d.stat().st_mtime, reverse=True)
    except OSError:
        evidence = []
    for stale in evidence[max(keep, 0):]:
        # Another gate may have just created its directory and not spawned
        # validate yet. A young directory without a plan isn't stale.
        if not (stale / "plan.json").exists() and time.time() - stale.stat().st_mtime < 3600:
            continue
        shutil.rmtree(stale, ignore_errors=True)
    return removed


#: Red-step evidence (#2409 gate-red-step-logs-kept). The gate-log
#: directories above keep only the newest GATE_LOG_KEEP runs, so most
#: red rows lost their step logs within a day. A red row's failed and
#: NO_RESULT step logs, with their journal lines, are copied to
#: <evidence root>/runs/<run-id>/ instead, which that pruning never
#: touches, and the row's evidence_path names the copy. The evidence
#: root is bounded by age and total size, each log by a head-and-tail cap.
GATE_EVIDENCE_LOG_CAP_BYTES = 2 * 1024 * 1024
GATE_EVIDENCE_MAX_BYTES = 1024 * 1024 * 1024
GATE_EVIDENCE_MAX_AGE_DAYS = 30
#: One entry may take at most 1/GATE_EVIDENCE_ENTRY_SHARE of the root's
#: bound: a run with hundreds of red steps keeps every step's log with a
#: smaller head and tail, and the root stays inside its bound.
GATE_EVIDENCE_ENTRY_SHARE = 4
#: How long a finishing gate waits for another gate's copy or prune.
GATE_EVIDENCE_LOCK_WAIT_S = 30.0
_EVIDENCE_CUT_RESERVE = 512
_EVIDENCE_MANIFEST_RESERVE = 64 * 1024
_EVIDENCE_MIN_LOG_CAP = 4096
_EVIDENCE_BLOCK = 4096
#: Run-level journal events (no "step" field) left out of the copy:
#: one per step cgroup, and they say nothing about why a step was red.
_EVIDENCE_SKIPPED_RUN_EVENTS = frozenset({"containment"})
_JOURNAL_STEP = re.compile(rb'"step":"([^"\\]*)"')


def gate_evidence_root() -> Path:
    """The evidence root: $GATE_EVIDENCE_ROOT, else the sibling of the
    gate-log root (by default ~/.local/state/agent-utils/gate-evidence),
    so anything that redirects the gate-log root redirects this too."""
    configured = os.environ.get("GATE_EVIDENCE_ROOT")
    if configured:
        return Path(configured).expanduser()
    return gate_log_root().parent / "gate-evidence"


def _env_int(name: str, default: int, minimum: int) -> int:
    """A non-negative integer setting; an unusable value keeps the default."""
    raw = os.environ.get(name)
    if not raw:
        return default
    try:
        value = int(raw)
    except ValueError:
        return default
    return value if value >= minimum else default


def dagrun_log_name(step: str) -> str:
    """dagrun's step-log file name for `step`: its injective ASCII
    encoding of the tag (both engines write the same names)."""
    safe = bytearray()
    for byte in step.encode("utf-8"):
        if (ord("A") <= byte <= ord("Z") or ord("a") <= byte <= ord("z")
                or ord("0") <= byte <= ord("9") or byte in b"._-"):
            safe.append(byte)
        else:
            safe.extend(f"~{byte:02x}".encode("ascii"))
    return safe.decode("ascii") + ".log"


def _disk_bytes(size: int) -> int:
    """`size` rounded up to whole filesystem blocks."""
    return -(-size // _EVIDENCE_BLOCK) * _EVIDENCE_BLOCK


def _entry_bytes(path: Path) -> int:
    """Bytes an evidence entry uses: per file, the larger of its length
    and its allocated blocks, so a bound in bytes is a bound on disk."""
    total = 0
    for dirpath, _dirs, files in os.walk(path):
        for name in files:
            try:
                st = os.lstat(os.path.join(dirpath, name))
            except OSError:
                continue
            total += max(st.st_size, st.st_blocks * 512)
    return total


def prune_gate_evidence(*, root: Path | None = None, max_bytes: int | None = None,
                        max_age_days: float | None = None, room: int = 0,
                        now: float | None = None) -> list[str]:
    """Bound the evidence root (#2409): remove entries older than
    `max_age_days`, then the oldest (by modification time) until the
    entries total at most `max_bytes - room` bytes. Returns the names of
    the entries removed. $GATE_EVIDENCE_MAX_BYTES and
    $GATE_EVIDENCE_MAX_AGE_DAYS override the defaults."""
    root = root if root is not None else gate_evidence_root()
    if max_bytes is None:
        max_bytes = _env_int("GATE_EVIDENCE_MAX_BYTES", GATE_EVIDENCE_MAX_BYTES, 1)
    if max_age_days is None:
        max_age_days = _env_int("GATE_EVIDENCE_MAX_AGE_DAYS", GATE_EVIDENCE_MAX_AGE_DAYS, 0)
    now = time.time() if now is None else now
    runs = root / "runs"
    entries: list[tuple[float, str, Path, int]] = []
    try:
        children = list(runs.iterdir())
    except OSError:
        return []
    for child in children:
        try:
            st = child.lstat()
        except OSError:
            continue
        if stat.S_ISDIR(st.st_mode):
            entries.append((st.st_mtime, child.name, child, _entry_bytes(child)))
    entries.sort()
    removed: list[str] = []
    kept: list[tuple[float, str, Path, int]] = []
    for entry in entries:
        if now - entry[0] > max_age_days * 86400.0:
            shutil.rmtree(entry[2], ignore_errors=True)
            removed.append(entry[1])
        else:
            kept.append(entry)
    total = sum(entry[3] for entry in kept)
    for entry in kept:
        if total + room <= max_bytes:
            break
        shutil.rmtree(entry[2], ignore_errors=True)
        removed.append(entry[1])
        total -= entry[3]
    return removed


def _open_source(path: Path) -> tuple[int, int] | str:
    """(fd, size) of a regular source file, or why it cannot be read.
    No-follow and nonblocking, so a stale FIFO or symlink in a log
    directory can neither hang nor redirect the copy."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    except FileNotFoundError:
        return "absent"
    except OSError as exc:
        return f"unreadable ({exc.strerror or exc})"
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode):
        os.close(fd)
        return "not a regular file"
    return fd, st.st_size


def _write_private(path: Path, chunks: list[bytes]) -> int:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as out:
        for chunk in chunks:
            out.write(chunk)
    return sum(len(chunk) for chunk in chunks)


def _read_exactly(fd: int, offset: int, length: int) -> bytes:
    parts: list[bytes] = []
    while length > 0:
        part = os.pread(fd, min(length, 1 << 20), offset)
        if not part:
            break
        parts.append(part)
        offset += len(part)
        length -= len(part)
    return b"".join(parts)


def copy_capped(fd: int, size: int, dst: Path, cap: int) -> tuple[int, bool]:
    """Copy the first `size` bytes of `fd` to a new private file `dst`,
    at most `cap` bytes long: a longer source keeps its head and tail
    with a marked cut between them. Returns (bytes written, cut)."""
    if size <= cap:
        return _write_private(dst, [_read_exactly(fd, 0, size)]), False
    keep = max(cap - _EVIDENCE_CUT_RESERVE, 2)
    head, tail = keep // 2, keep - keep // 2
    marker = (f"\n[gate] EVIDENCE CUT (#2409): {size - head - tail} of {size} bytes omitted "
              f"here; kept the first {head} and the last {tail} bytes\n").encode()
    return _write_private(dst, [_read_exactly(fd, 0, head), marker,
                                _read_exactly(fd, size - tail, tail)]), True


def _journal_selection(fd: int, size: int, steps: set[str], cap: int) -> tuple[list[bytes], dict[str, object]]:
    """The run journal's lines about `steps` (records whose "step" is
    one of them, including the test_start/test_end boundaries) and its
    run-level records (no "step"; containment records left out), in
    order. Whole lines only; past `cap` bytes the middle is replaced by
    one gate_evidence_cut record, so the copy stays valid JSONL."""
    keep = max(cap - _EVIDENCE_CUT_RESERVE, 2)
    head_budget, tail_budget = keep // 2, keep - keep // 2
    head: list[bytes] = []
    head_bytes = 0
    tail: list[bytes] = []
    tail_bytes = 0
    tail_start = 0
    selected = 0
    selected_bytes = 0
    unparsed = 0
    in_head = True
    with os.fdopen(os.dup(fd), "rb") as fh:
        os.lseek(fh.fileno(), 0, os.SEEK_SET)
        remaining = size
        for line in fh:
            if remaining <= 0:
                break
            line = line[:remaining]
            remaining -= len(line)
            # Fast path: dagrun writes compact JSON, so a record about one
            # other step is skipped without decoding it.
            named = _JOURNAL_STEP.findall(line)
            if len(named) == 1 and named[0].decode("utf-8", "replace") not in steps:
                continue
            try:
                record = json.loads(line)
            except ValueError:
                unparsed += 1
                continue
            if not isinstance(record, dict):
                unparsed += 1
                continue
            step = record.get("step")
            if step is None:
                if record.get("event") in _EVIDENCE_SKIPPED_RUN_EVENTS:
                    continue
            elif step not in steps:
                continue
            if not line.endswith(b"\n"):
                line += b"\n"
            selected += 1
            selected_bytes += len(line)
            if in_head and head_bytes + len(line) <= head_budget:
                head.append(line)
                head_bytes += len(line)
                continue
            in_head = False
            tail.append(line)
            tail_bytes += len(line)
            while tail_bytes > tail_budget and tail_start < len(tail):
                tail_bytes -= len(tail[tail_start])
                tail_start += 1
            if tail_start > 4096:
                del tail[:tail_start]
                tail_start = 0
    tail = tail[tail_start:]
    omitted = selected - len(head) - len(tail)
    chunks = list(head)
    if omitted:
        chunks.append((json.dumps({
            "event": "gate_evidence_cut", "issue": "#2409", "omitted_lines": omitted,
            "omitted_bytes": selected_bytes - head_bytes - tail_bytes,
        }, sort_keys=True) + "\n").encode())
    chunks.extend(tail)
    return chunks, {"lines": selected, "kept_lines": len(head) + len(tail),
                    "truncated": bool(omitted), "unparsed_lines": unparsed}


def _evidence_lock(root: Path, wait_s: float) -> int | None:
    """An exclusive lock on the evidence root, or None after `wait_s`."""
    fd = os.open(root / "lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    deadline = time.monotonic() + wait_s
    while True:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return fd
        except BlockingIOError:
            if time.monotonic() >= deadline:
                os.close(fd)
                return None
            time.sleep(0.1)


@dataclasses.dataclass
class _EvidenceStep:
    """One red step's line in an evidence entry's manifest.json."""

    step: str
    result: str  # "failed" or "incomplete" (NO_RESULT)
    log: str | None = None  # the copied file's name in the entry
    bytes: int | None = None  # the source log's length
    kept_bytes: int | None = None
    truncated: bool = False
    missing: str | None = None  # why there was no log to copy


def _copy_red_evidence(root: Path, run_id: str, log_dir: Path, failed: set[str],
                       incomplete: set[str]) -> tuple[Path | None, str]:
    """Plan, prune, then copy; the caller holds the root's lock."""
    log_cap = _env_int("GATE_EVIDENCE_LOG_CAP_BYTES", GATE_EVIDENCE_LOG_CAP_BYTES,
                       _EVIDENCE_MIN_LOG_CAP)
    max_bytes = _env_int("GATE_EVIDENCE_MAX_BYTES", GATE_EVIDENCE_MAX_BYTES, 1)
    red = sorted(failed | incomplete)
    steps = [_EvidenceStep(step, "failed" if step in failed else "incomplete") for step in red]
    sources: dict[str, tuple[int, int]] = {}
    journal: tuple[int, int] | None = None
    try:
        for item in steps:
            opened = _open_source(log_dir / dagrun_log_name(item.step))
            if isinstance(opened, str):
                item.missing = opened
            else:
                sources[item.step] = opened
                item.bytes = opened[1]
        opened_journal = _open_source(log_dir / "journal.jsonl")
        journal_missing = opened_journal if isinstance(opened_journal, str) else None
        journal = None if isinstance(opened_journal, str) else opened_journal
        if not sources and journal is None:
            return None, (f"no step log or journal for {len(red)} red step(s) in {log_dir} "
                          f"(journal {journal_missing})")
        # Every present log, and the journal, share the entry budget.
        parts = len(sources) + (journal is not None)
        budget = max(max_bytes // GATE_EVIDENCE_ENTRY_SHARE - _EVIDENCE_MANIFEST_RESERVE, 0)
        cap = min(log_cap, max(_EVIDENCE_MIN_LOG_CAP, budget // max(parts, 1)))
        planned = _EVIDENCE_MANIFEST_RESERVE + sum(
            _disk_bytes(min(size, cap)) for _fd, size in sources.values())
        if journal is not None:
            planned += _disk_bytes(min(journal[1], cap))
        if planned > max_bytes:
            return None, (f"{len(red)} red steps need {planned} bytes, over the root's "
                          f"{max_bytes}-byte bound")
        prune_gate_evidence(root=root, max_bytes=max_bytes, room=planned)
        (root / "runs").mkdir(mode=0o700, exist_ok=True)
        entry = root / "runs" / run_id
        entry.mkdir(mode=0o700)
        errors: list[str] = []
        for item in steps:
            if item.step not in sources:
                continue
            fd, size = sources[item.step]
            name = dagrun_log_name(item.step)
            try:
                item.kept_bytes, item.truncated = copy_capped(fd, size, entry / name, cap)
                item.log = name
            except OSError as exc:
                errors.append(f"{name}: {exc}")
        journal_info: dict[str, object] = {"file": None, "missing": journal_missing}
        if journal is not None:
            try:
                chunks, info = _journal_selection(journal[0], journal[1], set(red), cap)
                journal_info.update(info)
                journal_info.update(bytes=journal[1], file="journal.jsonl",
                                    kept_bytes=_write_private(entry / "journal.jsonl", chunks))
            except OSError as exc:
                errors.append(f"journal.jsonl: {exc}")
        manifest = {"issue": "#2409", "run_id": run_id, "source_log_dir": str(log_dir),
                    "created_utc": _utc(time.time()), "log_cap_bytes": cap,
                    "steps": [dataclasses.asdict(item) for item in steps],
                    "journal": journal_info, "errors": errors}
        _write_private(entry / "manifest.json",
                       [(json.dumps(manifest, indent=1, sort_keys=True) + "\n").encode()])
        kept = sum(1 for item in steps if item.log)
        note = (f"{kept} of {len(red)} red step log(s)"
                + (", journal lines" if journal_info["file"] else ", no journal")
                + (f"; {len(errors)} copy error(s): {'; '.join(errors)}" if errors else ""))
        return entry, note
    finally:
        for fd, _size in sources.values():
            os.close(fd)
        if journal is not None:
            os.close(journal[0])


def keep_red_evidence(run_id: str, log_dir: Path, failed: set[str],
                      incomplete: set[str]) -> str | None:
    """Keep a red run's failed and NO_RESULT step logs past the gate-log
    pruning (#2409) and return the entry's path for the ledger row, or
    None (green run, nothing to copy, or the copy failed). A finished
    gate always applies the root's age and size bounds. Best effort and
    in-process: any failure is printed, and the gate's verdict and exit
    status never depend on it."""
    root = gate_evidence_root()
    red = set(failed) | set(incomplete)
    lock: int | None = None
    try:
        if not red and not root.is_dir():
            return None
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        lock = _evidence_lock(root, GATE_EVIDENCE_LOCK_WAIT_S)
        if lock is None:
            if red:
                print(f"gate: warning: red-step evidence not kept: {root} stayed locked for "
                      f"{GATE_EVIDENCE_LOCK_WAIT_S:.0f}s; the verdict is unchanged (#2409)", flush=True)
            return None
        if not red:
            prune_gate_evidence(root=root)
            return None
        started = time.monotonic()
        entry, note = _copy_red_evidence(root, run_id, log_dir, set(failed), set(incomplete))
        if entry is None:
            print(f"gate: warning: red-step evidence not kept: {note}; the verdict is "
                  "unchanged (#2409)", flush=True)
            return None
        print(f"gate: red-step evidence kept in {entry} ({note}; "
              f"{time.monotonic() - started:.2f}s; outlives the gate-log pruning, #2409)", flush=True)
        return str(entry)
    except Exception as exc:  # best effort: never the verdict
        print(f"gate: warning: red-step evidence not kept: {type(exc).__name__}: {exc}; "
              "the verdict is unchanged (#2409)", flush=True)
        return None
    finally:
        if lock is not None:
            os.close(lock)


#: The known-red list (#2114): in-repo, versioned, every entry with
#: its tracking issue and an expiry. $GATE_KNOWN_RED overrides (tests).
DEFAULT_KNOWN_RED = Path(__file__).resolve().parent.parent / "validation" / "known-red.toml"


def known_red_path() -> Path:
    return Path(os.environ.get("GATE_KNOWN_RED") or DEFAULT_KNOWN_RED).expanduser()


def _known_red_today() -> dt.date:
    raw = os.environ.get("GATE_KNOWN_RED_TODAY")
    if raw:
        try:
            return dt.date.fromisoformat(raw)
        except ValueError:
            pass
    return dt.datetime.now(dt.timezone.utc).date()


# An entry expires at most this many days ahead of today (#2536): a known red is
# re-shown on main, or it leaves the list.
KNOWN_RED_MAX_DAYS = 14
# How much of a failed step's log is read: the whole log, up to this bound (a Rust step's log is
# near a megabyte, and its failures can be anywhere in it). A longer log cannot be read whole, so
# it shows nothing known.
KNOWN_RED_LOG_LIMIT_BYTES = 32 * 1024 * 1024
# The shortest literal run a signature must contain, so that it names something specific.
KNOWN_RED_MIN_SIGNATURE_LITERAL = 12

# Short texts that no real failure form matches: an expression that matches one of them (the empty
# string, any character, a word boundary, a digit) would match nearly any log.
_TOO_BROAD_PROBES = ("", "a", " ", "x1", "\n", "_")
# Real failure lines of different gate steps, each a verbatim part of a line in kept gate
# evidence (2026-11-28 to 12-01; test names and assertion texts only). A known-red signature names
# ONE failure: one that matches the failures of more than one of these steps is too broad to be
# anyone's known form.
_CORPUS_FAILURE_LINES = (
    ("python.wrkslots.shard-13", "AssertionError: assert set() == {'argv', 'environ'}"),
    ("python.wrkslots.shard-1", "AssertionError: assert 'DELETABLE' == 'UNKNOWN'"),
    ("vibe-talk.check.documents-read-browser", "AssertionError: the server voice was never asked to say the document"),
    ("vibe-talk.check.islands-browser", "AssertionError: desk-1280: the steps back after the trim brought nothing older"),
    ("vibe-talk.check.search-typing-stays-browser", "FAIL: typing a search moved the row being read:"),
    ("vibe-talk.shots.screenshots-desks", "state '82-agent-replies-jump' was NOT reached: the walk into it did not complete (TimeoutError)"),
    ("rust.agent-teams.test", "panicked at agent-teams/tests/model_harness.rs:1062:5:"),
    ("rust.gh-paced.test", "panicked at gh-paced/tests/replay.rs:2161:5:"),
    ("rust.dagrun.test", "called `Result::unwrap()` on an `Err` value: Unavailable(\"malformed stat\")"),
    ("vibe-talk.check.labels-browser", "AssertionError: phone-dark: Enter on the first option did not pick Pinned"),
    ("vibe-talk.check.search-unmatched-browser", "AssertionError: desk: All channels did not interleave the other channel's hit"),
    ("rust.agentctl.test", "assertion failed: created.status.success()"),
    ("rust.merge-queue.test", "##TEST-END cli_run/cli_run::adaptive_window_grows_on_landings_and_halves_on_a_red_that_timed_out failed"),
    ("vibe-talk.shots.screenshots-phones", "state '153-label-longpress-sheet' was NOT reached: the walk into it did not complete (Error)"),
    ("vibe-talk.check.page-update-reload-browser", "TimeoutError: Page.wait_for_selector: Timeout 20000ms exceeded."),
    ("vibe-talk.check.mention-jump-browser", "TimeoutError: Page.wait_for_function: Timeout 20000ms exceeded."),
    ("vibe-talk.check.keyboard-browser", "AssertionError: back from Settings the list was at 3918, not where the reader left it (3945)"),
    ("vibe-talk.check.read-aloud-blocks-browser", "AssertionError: the blocks were not each asked for once, in order: [0, 0, 1, 2, 3]"),
    ("python.agentctl.shard-1", "AssertionError: assert ['identity', 'served'] == ['identity']"),
    ("vibe-talk.check.scroll-stability-browser", "AssertionError: desk-1280: scrolled to the head of the long thread, no older page was asked for"),
    ("python.wrkslots.shard-9", "AssertionError: assert 4096 == 0"),
)
# Real text of PASSING runs, each a verbatim part of a line in kept gate logs: a signature that
# matches any of it matches logs that show no failure at all.
_CORPUS_PASSING_LINES = (
    "##TEST-START cli_run/cli_run::batch_gate_below_the_rate_forces_width_one",
    "##TEST-END cli_run/cli_run::batch_gate_below_the_rate_forces_width_one ok",
    "case-timings run-cargo: 35 case(s), 35 passed, 0 failed across 2 test binar(ies)",
    "test result: ok. 3 passed; 0 failed; 5 filtered out",
    "  ok    81-agent-replies-on-own-root   1280x800, 2442+ colours, largest flat area 72.2%",
    "    raise SystemExit(main())",
    "playwright._impl._errors.TargetClosedError: Target page, context or browser has been closed",
    "running 3 tests",
    "333 passed, 2181 deselected in 968.00s (0:16:08)",
)


def _longest_literal(source: str) -> int:
    """The longest run of characters a regular expression matches literally: letters, digits,
    spaces and escaped punctuation, broken by any class, escape class, group, anchor, wildcard,
    and the character a quantifier applies to. Alternation is refused before this is asked."""
    best = run = 0
    at = 0
    if source.startswith("(?") and ")" in source and source.index(")") < 8 \
            and set(source[2:source.index(")")]) <= set("aiLmsux"):
        at = source.index(")") + 1
    while at < len(source):
        char = source[at]
        width = 1
        literal = False
        if char == "\\" and at + 1 < len(source):
            width = 2
            literal = not source[at + 1].isalnum()
        elif char not in ".^$*+?{}[]()|":
            literal = True
        follower = source[at + width] if at + width < len(source) else ""
        if literal and follower not in ("*", "?", "{"):
            run += 1
            best = max(best, run)
        else:
            run = 0
        at += width
    return best


def _has_alternation(source: str) -> bool:
    """Whether `source` has a | outside a character class (escaped bars do not count)."""
    in_class = False
    at = 0
    while at < len(source):
        char = source[at]
        if char == "\\":
            at += 2
            continue
        if in_class:
            in_class = char != "]"
        elif char == "[":
            in_class = True
            if source[at + 1:at + 2] == "]":
                at += 1
        elif char == "|":
            return True
        at += 1
    return False


def _known_red_signatures(entry: dict[str, object]) -> list[re.Pattern[str]]:
    """The compiled signatures of `entry` (one, or a list of them). Refused: none; one that does
    not compile; one with alternation (list the forms instead); one with no literal run of
    KNOWN_RED_MIN_SIGNATURE_LITERAL characters; one that matches a trivial text, any real
    passing-run line, or the real failures of more than one step."""
    raw = entry.get("signature")
    sources = [raw] if isinstance(raw, str) else raw
    if not isinstance(sources, list) or not sources \
            or not all(isinstance(one, str) and one for one in sources):
        raise ValueError("needs signature: one regular expression, or a list of them, matched "
                         "inside the failure")
    patterns: list[re.Pattern[str]] = []
    for one in sources:
        assert isinstance(one, str)
        try:
            pattern = re.compile(one, re.MULTILINE)
        except re.error as exc:
            raise ValueError(f"its signature {one!r} is not a regular expression: {exc}") from exc
        if _has_alternation(one):
            raise ValueError(f"its signature {one!r} has alternation; list each form as its own "
                             "signature")
        if _longest_literal(one) < KNOWN_RED_MIN_SIGNATURE_LITERAL:
            raise ValueError(f"its signature {one!r} has no literal text of at least "
                             f"{KNOWN_RED_MIN_SIGNATURE_LITERAL} characters")
        probe = next((text for text in _TOO_BROAD_PROBES if pattern.search(text) is not None), None)
        if probe is not None:
            raise ValueError(f"its signature {one!r} matches {probe!r}, so almost any text would match")
        passing = next((line for line in _CORPUS_PASSING_LINES if pattern.search(line)), None)
        if passing is not None:
            raise ValueError(f"its signature {one!r} matches text of passing runs ({passing!r})")
        steps = {step for step, line in _CORPUS_FAILURE_LINES if pattern.search(line)}
        if len(steps) > 1:
            raise ValueError(f"its signature {one!r} matches the failures of {len(steps)} different "
                             f"steps ({', '.join(sorted(steps)[:3])}), so it names no one form")
        patterns.append(pattern)
    return patterns


@dataclasses.dataclass(frozen=True)
class _KnownRedForm:
    """One loaded known-red entry, of one of three kinds: a test form (the exact failing test
    ids in `tests`, and `signatures` matched inside each one's own failure block), a walk form
    (`no_tests`, its signatures matched on the walk's one final error line) or a CPU-timeout
    form (`culprit`, the exact test the run journal names)."""
    entry: dict[str, object]
    signatures: list[re.Pattern[str]]
    culprit: str
    tests: list[str]
    no_tests: bool


def _known_red_form(entry: dict[str, object]) -> _KnownRedForm:
    step = str(entry["step"])
    if any(char in step for char in "*?["):
        raise ValueError("step must be one exact step name, not a glob")
    cpu = entry.get("cpu_timeout", False)
    no_tests = entry.get("no_tests", False)
    if not isinstance(cpu, bool) or not isinstance(no_tests, bool):
        raise ValueError("cpu_timeout and no_tests must be true or false")
    tests = entry.get("tests", [])
    if not isinstance(tests, list) or not all(isinstance(one, str) and one.strip() for one in tests):
        raise ValueError("tests must be a list of exact failing test ids")
    if any(any(char in one for char in "*?[") and not one.endswith(")") for one in tests):
        raise ValueError("tests must be exact failing test ids, not globs")
    if cpu:
        culprit = entry.get("culprit")
        if not isinstance(culprit, str) or not culprit.strip():
            raise ValueError("a cpu_timeout entry needs culprit: the exact test id the run journal "
                             "names when the step ran out of CPU time")
        if "signature" in entry or tests or no_tests:
            raise ValueError("a cpu_timeout entry is matched in the run journal: it has a culprit "
                             "and no signature, tests or no_tests")
        return _KnownRedForm(entry, [], culprit, [], False)
    if "culprit" in entry:
        raise ValueError("culprit belongs to a cpu_timeout entry")
    signatures = _known_red_signatures(entry)
    if no_tests:
        if tests:
            raise ValueError("an entry with no_tests names no tests")
        if not (step.endswith("-browser") or step.startswith("vibe-talk.shots.")):
            raise ValueError("no_tests is only for a browser walk or screenshots step (a name "
                             "ending -browser, or vibe-talk.shots.*); other steps report their tests")
        return _KnownRedForm(entry, signatures, "", [], True)
    if not tests:
        raise ValueError("needs tests: the exact ids of the failing tests this form covers")
    return _KnownRedForm(entry, signatures, "", tests, False)


def known_red_entries() -> tuple[list[dict[str, object]], str | None]:
    """(entries, problem): the versioned known-red list (#2114, #2536).

    Each entry needs `step` (one exact step name), `issue`, `main_control` (how the failure
    was shown on main), `expires` (an ISO date, compared with today's UTC date, at most
    KNOWN_RED_MAX_DAYS ahead), and one form: `tests` (the exact failing test ids) with
    `signature` (matched inside each one's own failure block); `no_tests = true` with
    `signature` (a walk step, matched on its one final error line); or `cpu_timeout = true`
    with `culprit` (the exact test the run journal names). A missing file means no known-red
    steps. A list with any entry that breaks these rules labels NOTHING (an unknown red must
    never become known-red by accident), and the problem, naming the entry, is reported for
    the gate log."""
    loaded, problem, _blob = _known_red_load()
    return [form.entry for form in loaded], problem


def _known_red_load() -> tuple[list[_KnownRedForm], str | None, str]:
    """`known_red_entries`, each entry loaded with its compiled form."""
    path = known_red_path()
    try:
        raw = path.read_bytes()
    except FileNotFoundError:
        return [], None, "none"
    except OSError as exc:
        return [], f"known-red list {path} is unreadable: {exc}", "none"
    blob = hashlib.sha1(f"blob {len(raw)}\0".encode() + raw).hexdigest()
    try:
        parsed = tomllib.loads(raw.decode("utf-8"))
        # Exact shape, or a typo'd [[known_red]] would make the whole
        # list vanish silently and land green under a narrow plan.
        if parsed.get("version") != 2 or not set(parsed) <= {"version", "known-red"}:
            raise ValueError(f"want version = 2 and [[known-red]] only, got {sorted(parsed)}")
        # A list with no entries is valid: nothing is known-red.
        entries = parsed.get("known-red", [])
        if not isinstance(entries, list):
            raise ValueError("known-red must be [[known-red]] entries")
        latest = _known_red_today() + dt.timedelta(days=KNOWN_RED_MAX_DAYS)
        out: list[_KnownRedForm] = []
        for entry in entries:
            if not isinstance(entry, dict) or not isinstance(entry.get("step"), str):
                raise ValueError("each entry needs a step")
            name = f"entry for {entry['step']}"
            for key in ("issue", "expires", "main_control"):
                if not isinstance(entry.get(key), str) or not str(entry[key]).strip():
                    raise ValueError(f"{name} needs {key}")
            expires = dt.date.fromisoformat(str(entry["expires"]))
            if expires > latest:
                raise ValueError(f"{name} expires {expires}, more than {KNOWN_RED_MAX_DAYS} "
                                 f"days ahead (at most {latest})")
            try:
                out.append(_known_red_form(entry))
            except ValueError as exc:
                raise ValueError(f"{name}: {exc}") from exc
        return out, None, blob
    except Exception as exc:
        return [], f"known-red list {path} is malformed: {exc}", blob


def _step_failure_text(log_dir: Path | None, step: str) -> str | None:
    """The failed step's WHOLE log in the run's log directory, under dagrun's file name for the
    step. None when it cannot be read, or is longer than KNOWN_RED_LOG_LIMIT_BYTES."""
    if log_dir is None:
        return None
    try:
        path = log_dir / dagrun_log_name(step)
        if path.stat().st_size > KNOWN_RED_LOG_LIMIT_BYTES:
            return None
        return path.read_bytes().decode("utf-8", errors="replace")
    except OSError:
        return None


def _step_end_event(log_dir: Path | None, step: str,
                    kind: str = "step_end") -> dict[str, object] | None:
    """The run journal's last `kind` event (step_end, cpu_timeout) for
    `step`, or None."""
    if log_dir is None:
        return None
    found: dict[str, object] | None = None
    try:
        with open(log_dir / "journal.jsonl", encoding="utf-8", errors="replace") as journal:
            for line in journal:
                if f'"{kind}"' not in line:
                    continue
                try:
                    event = json.loads(line)
                except ValueError:
                    continue
                if isinstance(event, dict) and event.get("event") == kind \
                        and event.get("step") == step:
                    found = event
    except OSError:
        return None
    return found


# Verdicts that mean a test failed, in every runner's spelling.
_FAILED_VERDICTS = {"failed", "FAILED", "ERROR", "error", "not ok"}
_LIBTEST_LINE = re.compile(r"^test (.+?) \.\.\. (ok|FAILED|ignored)\b")
_DOCTEST_NAME = re.compile(r"^\S+ - .+ \(line \d+\)$")
_PYTEST_PROGRESS = re.compile(r"^(\S+::\S+) (PASSED|FAILED|ERROR|SKIPPED|XFAIL|XPASS)(?:\s+\[\s*\d+%\])?$")
_PYTEST_SUMMARY = re.compile(r"^(?:FAILED|ERROR) (\S+::.+?)(?: - .*)?$")
_TAP_LINE = re.compile(r"^(not ok|ok) \d+ - (.+)$")
_SPEC_LINE = re.compile(r"^(✖|✔) (.+?) \(\d+(?:\.\d+)?m?s\)$")
_UNITTEST_LINE = re.compile(r"^(FAIL|ERROR): (\w+) \(([\w.]+)\)$")


def _test_end(line: str) -> tuple[str, str] | None:
    """(name, verdict) for a line that ends a test, by the same rules as dagrun's test-boundary
    recogniser (py/dagrun/attribution.py): case_timings' "##TEST-END NAME VERDICT", libtest's
    "test NAME ... VERDICT" (a name with a space only in the doc-test shape), pytest's
    "PATH::ID VERDICT" (with a -v progress suffix) and TAP's "not ok N - NAME"; and, for the
    runners dagrun does not track, node --test's spec lines (with their duration, so the
    "failing tests:" header is not a test), pytest's short summary, and unittest's
    "FAIL: NAME (dotted.id)"."""
    raw = line.strip()
    if raw.startswith("##TEST-END "):
        parts = raw.removeprefix("##TEST-END ").split()
        if not parts:
            return None
        return parts[0], parts[1] if len(parts) > 1 else "end"
    match = _LIBTEST_LINE.match(raw)
    if match:
        name = match.group(1).strip()
        if " " in name and not _DOCTEST_NAME.match(name):
            return None
        return name, match.group(2)
    match = _PYTEST_PROGRESS.match(raw)
    if match:
        return match.group(1), match.group(2)
    match = _TAP_LINE.match(raw)
    if match:
        return match.group(2).strip(), match.group(1)
    match = _SPEC_LINE.match(raw)
    if match:
        return match.group(2), "failed" if match.group(1) == "✖" else "ok"
    match = _PYTEST_SUMMARY.match(raw)
    if match:
        return match.group(1), "FAILED"
    match = _UNITTEST_LINE.match(raw)
    if match:
        return f"{match.group(2)} ({match.group(3)})", "FAILED"
    return None


# Summary lines that count failures, so failures cut off above the tail still count: case_timings
# run-cargo, libtest, pytest, unittest, TAP and node's spec reporter.
_FAILURE_COUNTS = (
    re.compile(r"^case-timings run-cargo: \d+ case\(s\), \d+ passed, (\d+) failed", re.MULTILINE),
    re.compile(r"^test result: FAILED\. \d+ passed; (\d+) failed", re.MULTILINE),
    re.compile(r"^=+ .*?\b(\d+) failed\b", re.MULTILINE),
    re.compile(r"^(?:# fail|ℹ fail) (\d+)\s*$", re.MULTILINE),
)
_UNITTEST_SUMMARY = re.compile(r"^FAILED \((?:failures=(\d+))?(?:, )?(?:errors=(\d+))?\)$", re.MULTILINE)
_PANIC = re.compile(r"^thread '([^']+)'(?: \(\d+\))? panicked at", re.MULTILINE)
_WALK_FAILURE = re.compile(r"was NOT reached|^Traceback \(most recent call last\):", re.MULTILINE)


@dataclasses.dataclass(frozen=True)
class _Failures:
    """What a log tail shows: the tests it names as failed, whether it shows test boundaries at
    all, the failures it does not attribute to a named test (a panic on another thread, a
    traceback outside a unittest block, a summary counting more than are named), and the walk
    failures (an unreached screenshot state, a traceback)."""
    named: set[str]
    has_tests: bool
    unattributed: list[str]
    walk: int


def _failures(text: str) -> _Failures:
    named: set[str] = set()
    has_tests = False
    unittest_blocks = 0
    lines = text.splitlines()
    for at, line in enumerate(lines):
        ended = _test_end(line)
        if ended is not None:
            has_tests = True
            if ended[1] in _FAILED_VERDICTS:
                named.add(ended[0])
            if _UNITTEST_LINE.match(line.strip()):
                unittest_blocks += 1
        elif line.startswith("##TEST-START "):
            has_tests = True
        if line == "failures:":
            for listed in lines[at + 1:]:
                if not listed.startswith("    ") or not listed.strip():
                    break
                named.add(listed.strip())

    def is_named(thread: str) -> bool:
        return any(name == thread or name.endswith("::" + thread) or name.split("/", 1)[-1] == thread
                   for name in named)

    other = [f"a panic on thread {thread}" for thread in _PANIC.findall(text) if not is_named(thread)]
    tracebacks = text.count("Traceback (most recent call last):")
    other += ["a Python traceback"] * max(0, tracebacks - unittest_blocks)
    counted = max((int(n) for pattern in _FAILURE_COUNTS for n in pattern.findall(text)), default=0)
    for failures, errors in _UNITTEST_SUMMARY.findall(text):
        counted = max(counted, int(failures or 0) + int(errors or 0))
    if counted > len(named):
        other.append(f"a summary counting {counted} failed where {len(named)} are named")
    return _Failures(named, has_tests, other, len(_WALK_FAILURE.findall(text)))


# A failing test's own block in a log, by runner: case_timings run-cargo's "NAME:" header (up to
# the next such header or its summary), libtest's "---- NAME stdout ----", pytest's
# "____ NAME ____" in its FAILURES section, and unittest's "FAIL: NAME (id)" with its traceback.
_BLOCK_HEADERS = (
    re.compile(r"^(\S+::\S+):$"),
    re.compile(r"^---- (.+?) stdout ----$"),
    re.compile(r"^_{3,} (.+?) _{3,}$"),
    re.compile(r"^(?:FAIL|ERROR): (\w+ \([\w.]+\))$"),
)
_BLOCK_END = re.compile(r"^(?:case-timings run-cargo: |failures:$|test result: |=+ |-{20,}$|={20,}$)")


def _failure_blocks(text: str) -> dict[str, str]:
    """Each failure block in `text`, by the name its header gives."""
    blocks: dict[str, list[str]] = {}
    current: list[str] | None = None
    for line in text.splitlines():
        header = next((m for m in (h.match(line) for h in _BLOCK_HEADERS) if m), None)
        if header is not None:
            current = blocks.setdefault(header.group(1), [])
            continue
        if current is not None and _BLOCK_END.match(line):
            current = None
            continue
        if current is not None:
            current.append(line)
    return {name: "\n".join(lines) for name, lines in blocks.items()}


def _block_for(test: str, blocks: dict[str, str]) -> str | None:
    """The block of failing test `test`: its exact name, or, for pytest and libtest blocks that
    name only the test function, the block whose name ends the test id."""
    if test in blocks:
        return blocks[test]
    tail = re.split(r"::|/", test)[-1]
    for name, block in blocks.items():
        if name == tail or test.endswith("::" + name) or test.endswith("/" + name):
            return block
    return None


_WALK_ERROR_LINE = re.compile(r"(?:AssertionError|TimeoutError|Error): .+|.*was NOT reached.*|^FAIL: .+",
                              re.MULTILINE)


def _covers(form: _KnownRedForm, text: str) -> str:
    """Why `form` does not cover the failure `text` shows, or "" when it does.

    A test form covers a log whose failing tests are all among its exact `tests` (at least one),
    with nothing failing that no named test accounts for, and whose signature matches inside
    EACH failing test's own block. A walk form covers a log with no test boundaries and exactly
    one walk failure, whose final error line its signature matches."""
    found = _failures(text)
    if form.no_tests:
        if found.has_tests:
            return "the log shows test boundaries, so it is not a walk"
        if found.walk != 1:
            return f"{found.walk} walk failures where exactly one is covered"
        lines = _WALK_ERROR_LINE.findall(text)
        if not lines:
            return "the walk's error line is not recognised"
        if not any(p.search(lines[-1]) for p in form.signatures):
            return f"the walk's final error does not match: {lines[-1][:200]}"
        return ""
    if not found.named:
        return "no failing test is recognised in the log"
    other = sorted(set(found.named) - set(form.tests)) + found.unattributed
    if other:
        return f"failures the form does not cover: {', '.join(other)[:250]}"
    blocks = _failure_blocks(text)
    for test in sorted(found.named):
        block = _block_for(test, blocks)
        if block is None:
            return f"no failure block for {test}"
        if not any(p.search(block) for p in form.signatures):
            return f"the signature does not match inside {test}'s failure"
    return ""


def _failure_line(text: str) -> str:
    """The line of a failure text most likely to say what failed."""
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    for line in reversed(lines):
        if re.search(r"Error|FAIL|assert|panicked|TIMEOUT|was NOT reached", line):
            return line[:300]
    return lines[-1][:300] if lines else ""


def _in_flight_names(event: dict[str, object]) -> list[str]:
    raw = str(event.get("in_flight_tests") or "")
    return re.findall(r"(.+?)@[0-9]+(?:\.[0-9]+)?s(?:,|$)", raw)


def _known_red_hit(
    live: list[_KnownRedForm], text: str | None, end: dict[str, object] | None,
    boundary: dict[str, object] | None = None,
) -> tuple[_KnownRedForm | None, str]:
    """The first of a step's live entries whose form the failure shows, and, when none does, why.

    A CPU-timeout form matches the run journal: the step's step_end says cpu_timed_out; its
    cpu_timeout event names exactly the entry's culprit, with at most one test in flight (or
    only the culprit); and the WHOLE log shows no failing test and nothing unattributed, so a
    test that failed before the hang, anywhere in the log, is not excused. Text in the log never
    stands in for the journal. Test and walk forms are checked by `_covers` on the whole log."""
    why = ""
    for form in live:
        if form.culprit:
            if end is None or str(end.get("cpu_timed_out")).lower() != "true" or boundary is None:
                continue
            if str(boundary.get("culprit_test") or "") != form.culprit:
                continue
            count = str(boundary.get("in_flight_count", ""))
            if not count.isdigit():
                why = "its culprit matched, but the journal does not say how many tests were in flight"
                continue
            in_flight = _in_flight_names(boundary)
            if int(count) > 1 and any(name != form.culprit for name in in_flight):
                why = f"its culprit matched, but other tests were in flight: {', '.join(in_flight)[:250]}"
                continue
            if text is None:
                why = "its culprit matched, but the whole log cannot be read to rule out other failures"
                continue
            found = _failures(text)
            other = sorted(found.named) + found.unattributed
            if other:
                why = f"its culprit matched, but the log shows other failures: {', '.join(other)[:250]}"
                continue
            return form, ""
        if text is None:
            continue
        reason = _covers(form, text)
        if not reason:
            return form, ""
        why = why or reason
    return None, why


@dataclasses.dataclass(frozen=True)
class KnownRedVerdict:
    """`known_red_decide`'s answer: sorted step lists, and each listed
    step's match ({verdict, issue when matched, line when unmatched})."""
    known: list[str]
    unknown: list[str]
    expired: list[str]
    match: dict[str, dict[str, str]]
    problem: str | None
    blob: str = "none"


def known_red_decide(
    failed: set[str], today: dt.date | None = None, log_dir: Path | None = None,
) -> KnownRedVerdict:
    """The known-red verdict for a gate's failed steps (#2114, #2536).

    For each failed step that an unexpired entry names, the failure is
    checked against every such entry's form (`_known_red_hit`): `matched`
    (labelled known-red, with that entry's issue) when one fits,
    `new-signature` when none does, `no-text` when the step's log cannot
    be read and no entry is a CPU-timeout form. Only matched steps are
    known. A step that only
    expired entries name is unknown and listed as expired, so the entry
    gets renewed or removed."""
    entries, problem, blob = _known_red_load()
    day = today or _known_red_today()
    known: list[str] = []
    expired: list[str] = []
    match: dict[str, dict[str, str]] = {}
    for step in sorted(failed):
        named = [form for form in entries if str(form.entry["step"]) == step]
        live = [form for form in named if dt.date.fromisoformat(str(form.entry["expires"])) >= day]
        if not live:
            if named:
                expired.append(step)
            continue
        text = _step_failure_text(log_dir, step)
        end = _step_end_event(log_dir, step)
        boundary = _step_end_event(log_dir, step, "cpu_timeout")
        hit, why = _known_red_hit(live, text, end, boundary)
        if hit is not None:
            match[step] = {"verdict": "matched", "issue": str(hit.entry["issue"])}
            known.append(step)
        elif text is None and all(form.signatures for form in live):
            match[step] = {"verdict": "no-text"}
        else:
            match[step] = {"verdict": "new-signature", "line": why or _failure_line(text or "")}
    unknown = sorted(set(failed) - set(known))
    return KnownRedVerdict(known, unknown, expired, match, problem, blob)


def known_red_split(
    failed: set[str], today: dt.date | None = None, log_dir: Path | None = None,
) -> tuple[list[str], list[str], list[str]]:
    """(known, unknown, expired) for a gate's failed steps: the lists of
    `known_red_decide`. A step is known only when an unexpired entry
    names it and one of that entry's signatures matches its failure
    text in `log_dir`."""
    verdict = known_red_decide(failed, today, log_dir)
    return verdict.known, verdict.unknown, verdict.expired


def _utc(unix: float) -> str:
    return dt.datetime.fromtimestamp(unix, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _git_rev_parse(ref: str, root: Path | None = None, *, commit: bool = False) -> str | None:
    """The object `ref` names in `root`, or None. `--base=--all` must
    record no sha, not every ref in the repository, so a dash-led value
    never reaches git; a base passes commit=True, because a tree isn't
    a base either, while the spool's head-tree lookup stays general."""
    if not ref or ref.startswith("-"):
        return None
    try:
        done = subprocess.run(
            ["git", "rev-parse", "--verify", "--quiet",
             f"{ref}^{{commit}}" if commit else ref],
            cwd=root, capture_output=True, text=True, timeout=10
        )
        sha = done.stdout.strip()
        return sha if done.returncode == 0 and sha else None
    except Exception:
        return None


def _command_options(command: list[str], name: str) -> list[str]:
    """Every value a command names for one option, both spellings.

    Argparse accepts `--base REF` and `--base=REF` and lets the last one
    win, so a reader that only knew the first spelling would record the
    default for a lane that named something else entirely."""
    values = []
    for index, word in enumerate(command):
        if word == name and index + 1 < len(command):
            values.append(command[index + 1])
        elif word.startswith(name + "="):
            values.append(word.split("=", 1)[1])
    return values




def _alive(pid: object) -> bool:
    try:
        os.kill(int(str(pid)), 0)
        return True
    except (ProcessLookupError, ValueError, TypeError):
        return False


#: A normal ticket waiting longer than this is starving (#1219): the
#: queue view and a waiting gate's own output name the oldest such wait.
STARVATION_WARN_S = 2 * 3600.0


def _starvation_warning(
        tickets: list[tuple[Path, dict[str, object]]], now: float) -> str | None:
    """The starvation warning for these queued tickets, or None: the
    oldest normal (non-owner) wait past STARVATION_WARN_S."""
    waits = [
        now - _float_or(data.get("queued_at"), now)
        for _, data in tickets if not _is_owner_ticket(data)
    ]
    old = [wait for wait in waits if wait > STARVATION_WARN_S]
    if not old:
        return None
    return (f"warning: {len(old)} normal ticket(s) have waited over 2h; "
            f"oldest {_age_text(max(old))} (#1219 gate-admission-fairness)")


#: Interleave host setting (#1219): after this many consecutive owner
#: admissions the oldest waiting non-owner ticket goes next.
INTERLEAVE_DEFAULT = 2

#: Its own per-host file, for the same reason as the slot cap: an older
#: gate.py refuses a slots or blackout file holding unknown keys.
DEFAULT_INTERLEAVE_CONFIG = Path("~/.local/etc/agent-utils/gate-interleave.toml")


def interleave_config_path() -> Path:
    return Path(
        os.environ.get("GATE_INTERLEAVE_CONFIG") or DEFAULT_INTERLEAVE_CONFIG
    ).expanduser()


def interleave_after() -> tuple[int, str]:
    """How many consecutive owner admissions trigger an interleave, and
    what decided it. $GATE_INTERLEAVE_AFTER (the test and override hook)
    wins over the per-host file (only `after_owners = N`); no valid
    setting means the default 2. An unusable value never changes it."""

    raw = os.environ.get("GATE_INTERLEAVE_AFTER")
    if raw is not None:
        try:
            value = int(raw)
        except ValueError:
            value = 0
        if value >= 1:
            return value, f"env GATE_INTERLEAVE_AFTER={raw}"
        return INTERLEAVE_DEFAULT, f"env GATE_INTERLEAVE_AFTER={raw!r} is not a positive count; default 2"
    path = interleave_config_path()
    try:
        text = path.read_text(encoding="utf-8")
    except (FileNotFoundError, OSError):
        return INTERLEAVE_DEFAULT, "default 2"
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        return INTERLEAVE_DEFAULT, f"host file {path} is not TOML; default 2"
    value = parsed.get("after_owners")
    if set(parsed) != {"after_owners"} or isinstance(value, bool) \
            or not isinstance(value, int) or value < 1:
        return INTERLEAVE_DEFAULT, f"host file {path} must hold only `after_owners = N` (N >= 1); default 2"
    return value, f"host file {path}"


#: How long a queued rerun waits before promotion (#2085), in minutes.
RERUN_PROMOTE_DEFAULT_MIN = 30.0
DEFAULT_RERUN_PROMOTE_CONFIG = Path("~/.local/etc/agent-utils/gate-rerun-promote.toml")


def rerun_promote_after_s() -> tuple[float, str]:
    """Seconds a rerun must queue before the fair lane promotes it
    (#2085 gate-rerun-fair-lane), and what decided it.
    $GATE_RERUN_PROMOTE_MIN (minutes; the test and override hook) wins,
    then `after_minutes = N` in $GATE_RERUN_PROMOTE_CONFIG or
    ~/.local/etc/agent-utils/gate-rerun-promote.toml (its own file, so
    an older gate.py reading the interleave file is undisturbed); no
    valid setting means 30 minutes. An unusable value never changes
    it, matching interleave_after."""
    raw = os.environ.get("GATE_RERUN_PROMOTE_MIN")
    if raw is not None:
        try:
            value = float(raw)
        except ValueError:
            value = 0.0
        if value > 0:
            return value * 60.0, f"env GATE_RERUN_PROMOTE_MIN={raw}"
        return (RERUN_PROMOTE_DEFAULT_MIN * 60.0,
                f"env GATE_RERUN_PROMOTE_MIN={raw!r} is not a positive number of minutes; default 30")
    path = Path(os.environ.get("GATE_RERUN_PROMOTE_CONFIG")
                or DEFAULT_RERUN_PROMOTE_CONFIG).expanduser()
    try:
        text = path.read_text(encoding="utf-8")
    except (FileNotFoundError, OSError):
        return RERUN_PROMOTE_DEFAULT_MIN * 60.0, "default 30 minutes"
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        return RERUN_PROMOTE_DEFAULT_MIN * 60.0, f"host file {path} is not TOML; default 30 minutes"
    value = parsed.get("after_minutes")
    if (set(parsed) != {"after_minutes"} or isinstance(value, bool)
            or not isinstance(value, (int, float)) or value <= 0):
        return (RERUN_PROMOTE_DEFAULT_MIN * 60.0,
                f"host file {path} must hold only `after_minutes = N` (N > 0); default 30 minutes")
    return float(value) * 60.0, f"host file {path}"


def _is_interleave_marked(data: dict[str, object]) -> bool:
    """Marked `interleave:` by the external stopgap (#1219): a normal
    ticket for every ordering and counting purpose, never owner tier."""
    reason = data.get("priority_reason")
    return isinstance(reason, str) and reason.startswith("interleave:")


#: Merge-queue deferral host file (#1406): a sibling of the slots file, for
#: the same reason as the phase-priority and interleave files — an older
#: gate.py refuses gate.toml holding anything but [[blackout]] tables and
#: caps at 1 on unknown gate-slots.toml keys.
DEFAULT_DEFER_CONFIG = Path("~/.local/etc/agent-utils/gate-defer.toml")

#: Where observe mode records would-have-deferred checks (#1489).
DEFAULT_DEFER_OBSERVE_LOG = Path("~/.local/state/agent-utils/gate-defer-observe.jsonl")

#: The shared measurement-holds directory every team on the host writes
#: to (#1521); a host may point it elsewhere or disable it with "".
DEFAULT_SHARED_HOLDS_DIR = "~/.local/state/measurement-holds"

#: Where expired/malformed hold reports are remembered so an expired
#: hold is reported once and a malformed one only hourly (#1521).
DEFAULT_HOLD_REPORT_STATE = Path("~/.local/state/agent-utils/gate-defer-hold-reports.json")

#: Seconds before a still-malformed (or marker-missing) hold is reported
#: again (#1521).
HOLD_REPORT_REPEAT_S = 3600.0

#: How often a deferred gate re-checks the protected units (#1406).
DEFER_POLL_DEFAULT_S = 1.0

#: The largest max_hold_seconds a declaration may claim (#1521): a
#: measurement window, not an era.  Anything past it (or non-finite)
#: is an invalid field -- malformed and deferring, never an overflow
#: out of the expiry arithmetic.
MAX_HOLD_SECONDS = 366 * 24 * 3600.0


class DeferConfigError(RuntimeError):
    """The defer config exists but cannot be used as written."""


@dataclasses.dataclass(frozen=True)
class DeferSettings:
    """Host deferral settings (#1406, #1489): the protected unit globs
    (none means no unit deferral) and the globs excluded from them, the
    measurement-holds directory (empty means none), the quiet command
    (empty means none), whether owner-priority gates defer, the mode
    ("enforce" waits, "observe" only records), the observe log path, and
    what decided it."""

    patterns: tuple[str, ...]
    owner_defers: bool
    source: str
    holds_dir: str = ""
    quiet_command: str = ""
    holds_root: str = ""
    excludes: tuple[str, ...] = ()
    mode: str = "enforce"
    observe_log: str = ""
    shared_holds_dir: str = DEFAULT_SHARED_HOLDS_DIR


def defer_config_path() -> Path:
    return Path(os.environ.get("GATE_DEFER_CONFIG") or DEFAULT_DEFER_CONFIG).expanduser()


_DEFER_KEYS = {"defer_unit_pattern", "defer_unit_exclude", "defer_mode", "defer_observe_log",
               "owner_defers", "defer_holds_dir", "defer_quiet_command", "defer_holds_root",
               "defer_shared_holds_dir"}


def _glob_list(value: object, key: str, source: str, *, list_required: bool = False) -> tuple[str, ...]:
    """One glob setting as a tuple (#1489): a single string, or a list of
    strings when the host names several. Anything else is malformed."""
    if isinstance(value, str):
        if list_required:
            raise DeferConfigError(
                f"gate defer config {source}: {key} must be a list of strings, not {value!r}"
            )
        return (value.strip(),) if value.strip() else ()
    if isinstance(value, list):
        globs: list[str] = []
        for item in value:
            if not isinstance(item, str) or not item.strip():
                raise DeferConfigError(
                    f"gate defer config {source}: {key} must hold only non-empty strings, "
                    f"not {item!r}"
                )
            globs.append(item.strip())
        return tuple(globs)
    raise DeferConfigError(
        f"gate defer config {source}: {key} must be a string or a list of strings, not {value!r}"
    )


def _defer_from_mapping(raw: dict[str, object], source: str) -> DeferSettings:
    if not set(raw) <= _DEFER_KEYS:
        raise DeferConfigError(
            f"gate defer config {source} may only set defer_unit_pattern, defer_unit_exclude, "
            "defer_mode, defer_observe_log, owner_defers, defer_holds_dir, defer_holds_root, "
            "defer_shared_holds_dir and defer_quiet_command"
        )
    patterns = _glob_list(raw.get("defer_unit_pattern", ""), "defer_unit_pattern", source)
    excludes = _glob_list(raw.get("defer_unit_exclude", []), "defer_unit_exclude", source,
                          list_required=True)
    mode = raw.get("defer_mode", "enforce")
    if not isinstance(mode, str) or mode not in ("enforce", "observe"):
        raise DeferConfigError(
            f"gate defer config {source}: defer_mode must be \"enforce\" or \"observe\", "
            f"not {mode!r}"
        )
    observe_log = raw.get("defer_observe_log", "")
    if not isinstance(observe_log, str):
        raise DeferConfigError(
            f"gate defer config {source}: defer_observe_log must be a string, "
            f"not {observe_log!r}"
        )
    owner_defers = raw.get("owner_defers", True)
    if not isinstance(owner_defers, bool):
        raise DeferConfigError(
            f"gate defer config {source}: owner_defers must be true or false, not {owner_defers!r}"
        )
    holds_dir = raw.get("defer_holds_dir", "")
    if not isinstance(holds_dir, str):
        raise DeferConfigError(
            f"gate defer config {source}: defer_holds_dir must be a string, not {holds_dir!r}"
        )
    quiet_command = raw.get("defer_quiet_command", "")
    if not isinstance(quiet_command, str):
        raise DeferConfigError(
            f"gate defer config {source}: defer_quiet_command must be a string, "
            f"not {quiet_command!r}"
        )
    holds_root = raw.get("defer_holds_root", "")
    if not isinstance(holds_root, str):
        raise DeferConfigError(
            f"gate defer config {source}: defer_holds_root must be a string, "
            f"not {holds_root!r}"
        )
    shared_holds_dir = raw.get("defer_shared_holds_dir", DEFAULT_SHARED_HOLDS_DIR)
    if not isinstance(shared_holds_dir, str):
        raise DeferConfigError(
            f"gate defer config {source}: defer_shared_holds_dir must be a string, "
            f"not {shared_holds_dir!r}"
        )
    return DeferSettings(
        patterns, owner_defers, source, holds_dir.strip(), quiet_command.strip(),
        holds_root.strip(), excludes, mode, observe_log.strip(), shared_holds_dir.strip(),
    )


def defer_settings() -> DeferSettings:
    """This host's deferral settings (#1406).

    The sibling host file $GATE_DEFER_CONFIG or
    ~/.local/etc/agent-utils/gate-defer.toml decides; for hosts that already
    keep their gate settings together, the same keys in the gate-slots file
    are read as a fallback. The $GATE_DEFER_UNIT_PATTERN,
    $GATE_DEFER_HOLDS_DIR and $GATE_DEFER_QUIET_COMMAND hooks (tests,
    one-off overrides) win per key, including an empty value, which disables
    that signal. No setting anywhere means no deferral. A file that exists
    but cannot be used as written raises DeferConfigError: it exists only
    because the host asked for protection, so a typo must not silently
    remove it."""

    path = defer_config_path()
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        text = None
    except OSError as exc:
        raise DeferConfigError(f"gate defer config {path} is unreadable: {exc}") from exc
    if text is not None:
        try:
            parsed = tomllib.loads(text)
        except tomllib.TOMLDecodeError as exc:
            raise DeferConfigError(f"gate defer config {path} is not TOML: {exc}") from exc
        settings = _defer_from_mapping(parsed, str(path))
    else:
        slots = slots_config_path()
        try:
            parsed_slots = tomllib.loads(slots.read_text(encoding="utf-8"))
        except Exception:
            parsed_slots = {}
        if set(parsed_slots) & _DEFER_KEYS:
            subset = {key: parsed_slots[key] for key in _DEFER_KEYS & set(parsed_slots)}
            settings = _defer_from_mapping(subset, str(slots))
        else:
            settings = DeferSettings((), True, f"no defer settings; {path} absent")
    env_pattern = os.environ.get("GATE_DEFER_UNIT_PATTERN")
    if env_pattern is not None:
        stripped = env_pattern.strip()
        settings = dataclasses.replace(
            settings, patterns=(stripped,) if stripped else (),
            source="env GATE_DEFER_UNIT_PATTERN"
        )
    env_mode = os.environ.get("GATE_DEFER_MODE")
    if env_mode is not None:
        if env_mode.strip() not in ("enforce", "observe"):
            raise DeferConfigError(
                f"GATE_DEFER_MODE must be \"enforce\" or \"observe\", not {env_mode!r}"
            )
        settings = dataclasses.replace(settings, mode=env_mode.strip())
    env_log = os.environ.get("GATE_DEFER_OBSERVE_LOG")
    if env_log is not None:
        settings = dataclasses.replace(settings, observe_log=env_log.strip())
    env_holds = os.environ.get("GATE_DEFER_HOLDS_DIR")
    if env_holds is not None:
        settings = dataclasses.replace(settings, holds_dir=env_holds.strip())
    env_root = os.environ.get("GATE_DEFER_HOLDS_ROOT")
    if env_root is not None:
        settings = dataclasses.replace(settings, holds_root=env_root.strip())
    env_quiet = os.environ.get("GATE_DEFER_QUIET_COMMAND")
    if env_quiet is not None:
        settings = dataclasses.replace(settings, quiet_command=env_quiet.strip())
    env_shared = os.environ.get("GATE_DEFER_SHARED_HOLDS_DIR")
    if env_shared is not None:
        settings = dataclasses.replace(settings, shared_holds_dir=env_shared.strip())
    return settings


def reload_defer_settings(
    last_good: DeferSettings,
) -> tuple[DeferSettings, str | None]:
    """Re-read the defer settings for one poll (#2064).

    The host file can change while a gate queues (signals dropped or
    added by the operator), and a queued gate must see that at its
    next poll, not at its next invocation. A file that has become
    malformed mid-wait keeps the last good settings: the returned
    problem names the failure so the caller can log it once, and
    protection is neither dropped nor fatal to the waiting gate."""
    try:
        return defer_settings(), None
    except DeferConfigError as exc:
        return last_good, str(exc)


def defer_poll_s() -> float:
    """Seconds between protected-unit checks for a deferred gate (#1406):
    $GATE_DEFER_POLL_S, else DEFER_POLL_DEFAULT_S. An unusable value means
    the default; the poll is always paced, never a busy loop."""

    raw = os.environ.get("GATE_DEFER_POLL_S")
    if raw:
        try:
            value = float(raw)
        except ValueError:
            value = 0.0
        if value > 0:
            return value
    return DEFER_POLL_DEFAULT_S


#: Cold-start needs (#2062) when neither a MemoryMax nor a measured
#: ledger peak exists: heavy is the agreed 32 GiB, light a single step.
MEMORY_NEED_COLD_GIB = {"heavy": 32.0, "light": 8.0}

#: Measured-peak need window (#2062 decay): the last this many gates'
#: peaks feed the percentile, and the estimate never exceeds this
#: fraction of MemTotal.
MEMORY_PEAK_WINDOW = 50
MEMORY_PEAK_TOTAL_FRACTION = 0.5


_MEMORY_FLOOR_MODULE: ModuleType | None = None


def _memory_floor() -> ModuleType:
    """The sibling shared reader (scripts/memory_floor.py), loaded once."""
    global _MEMORY_FLOOR_MODULE
    if _MEMORY_FLOOR_MODULE is not None:
        return _MEMORY_FLOOR_MODULE
    import importlib.util
    path = Path(__file__).with_name("memory_floor.py")
    spec = importlib.util.spec_from_file_location("agent_utils_memory_floor", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # dataclasses look their module up there
    spec.loader.exec_module(module)
    _MEMORY_FLOOR_MODULE = module
    return module


_ORPHAN_CUSTODY_MODULE: ModuleType | None = None


def _orphan_custody() -> ModuleType:
    """The sibling orphan-custody helper (scripts/orphan_custody.py), loaded once."""
    global _ORPHAN_CUSTODY_MODULE
    if _ORPHAN_CUSTODY_MODULE is not None:
        return _ORPHAN_CUSTODY_MODULE
    import importlib.util
    path = Path(__file__).with_name("orphan_custody.py")
    spec = importlib.util.spec_from_file_location("agent_utils_orphan_custody", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    _ORPHAN_CUSTODY_MODULE = module
    return module


def memory_class(args: argparse.Namespace, command: list[str], rerun: bool) -> str:
    """Job class for the floor (#2062): explicit, else light only for a
    `--rerun --selected` single step; --exclusive is always heavy."""
    raw = getattr(args, "memory_class", None) or os.environ.get("GATE_MEMORY_CLASS")
    if raw:
        return str(raw).strip().lower()
    if getattr(args, "cls", "shared") == "exclusive":
        return "heavy"
    selected = _selected_steps(command) if rerun else []
    if selected and _timing_sensitive_steps(selected):
        return "heavy"
    return "light" if selected else "heavy"


def _finite_need(raw: object, source: str) -> float:
    """A caller-passed need as a float, refusing non-finite values
    (#2062 follow-up): nan would silently weaken the floor, because
    every comparison against it is false."""
    try:
        value = float(raw)  # type: ignore[arg-type]
    except (TypeError, ValueError) as exc:
        raise ValueError(f"{source}={raw!r} is not a number") from exc
    if not math.isfinite(value) or value < 0:
        raise ValueError(f"{source} must be a finite, non-negative number, not {raw!r}")
    return value


def memory_need_gib(args: argparse.Namespace, cls: str) -> tuple[float, str]:
    """This job's need (#2062): --memory-need-gib/$GATE_MEMORY_NEED_GIB,
    then a launcher-passed MemoryMax ($GATE_MEMORY_MAX_GIB), then the
    largest measured peak the ledger records, then the cold default."""
    raw = getattr(args, "memory_need_gib", None)
    if raw is None:
        raw = os.environ.get("GATE_MEMORY_NEED_GIB")
    if raw not in (None, ""):
        return _finite_need(raw, "--memory-need-gib/$GATE_MEMORY_NEED_GIB"), "explicit need"
    raw_max = os.environ.get("GATE_MEMORY_MAX_GIB")
    if raw_max:
        return _finite_need(raw_max, "$GATE_MEMORY_MAX_GIB"), "MemoryMax"
    # Measured peaks only, from a bounded recent window (#2062 decay
    # follow-up): recorded NEEDS are never read back (a need gate.py
    # itself wrote once ratcheted the host's need up forever), and one
    # old giant scrolls out. The estimate is the 90th percentile of
    # the last MEMORY_PEAK_WINDOW peaks, capped at half of MemTotal
    # so a poisoned window still leaves a gate that can start.
    try:
        peaks = []
        for line in ledger_path(getattr(args, "ledger", None)).read_text().splitlines():
            try:
                peak = json.loads(line).get("memory_peak_gib")
            except json.JSONDecodeError:
                continue
            if (isinstance(peak, (int, float)) and not isinstance(peak, bool)
                    and math.isfinite(peak) and peak > 0):
                peaks.append(float(peak))
        if peaks:
            window = sorted(peaks[-MEMORY_PEAK_WINDOW:])
            estimate = window[math.ceil(0.9 * len(window)) - 1]
            try:
                _avail, total = _memory_floor().read_meminfo()
                estimate = min(estimate, MEMORY_PEAK_TOTAL_FRACTION * total)
            except Exception:
                pass  # no readable meminfo: the percentile stands alone
            return estimate, "measured peaks, recent window (ledger)"
    except OSError:
        pass
    return MEMORY_NEED_COLD_GIB[cls], f"cold-start default ({cls})"


def memory_verdict(cls: str, need_gib: float) -> dict[str, object]:
    # An older checkout copied without its sibling reader cannot check:
    # warn and proceed, like a broken defer probe, never wait forever.
    if not Path(__file__).with_name("memory_floor.py").is_file():
        return {"class": cls, "need_gib": need_gib, "floor_gib": None,
                "mem_available_gib": None, "mem_total_gib": None, "admit": True,
                "margin_gib": None,
                "source": "memory_floor.py absent in this checkout; not checking"}
    verdict: dict[str, object] = _memory_floor().check(cls, need_gib)
    return verdict


class _MemoryFloorRefused(Exception):
    """The memory floor has been unreadable for the whole persistence
    window: the wait ends in a clean refusal (exit 2), never a crash."""


def _memory_error_persist_s() -> float:
    """How long a meminfo error must persist before a waiting gate
    refuses (#2062 torn-read follow-up): $GATE_MEMORY_ERROR_PERSIST_S,
    else 300s. A single torn read never reaches it."""
    raw = os.environ.get("GATE_MEMORY_ERROR_PERSIST_S")
    if raw:
        try:
            value = float(raw)
        except ValueError:
            value = 0.0
        if value > 0:
            return value
    return 300.0


def _scope_peak_gib(run_id: str) -> float | None:
    """The admitted run's own cgroup memory.peak (#2062 decay).

    The gate's command runs in a systemd scope (agent-utils-gate-<id>);
    its cgroup peak counts every child at once, which a largest-child
    RSS cannot. Read it just after the command ends, before the scope
    is reaped; any failure returns None and the caller falls back."""
    try:
        shown = subprocess.run(
            ["systemctl", "--user", "show", f"agent-utils-gate-{run_id}.scope",
             "-p", "ControlGroup", "--value"],
            capture_output=True, text=True, timeout=10)
        group = shown.stdout.strip()
        if shown.returncode != 0 or not group:
            return None
        peak = Path("/sys/fs/cgroup", group.lstrip("/"), "memory.peak")
        return round(int(peak.read_text().strip()) / (1024.0 ** 3), 3)
    except Exception:
        return None


def _group_rss_gib(pgid: int) -> float:
    """Sum of live RSS over one process group (#2062 decay fallback):
    children sampled while the gate runs, so simultaneous children
    count together, unlike the largest single child's RSS."""
    total_kib = 0.0
    for entry in Path("/proc").glob("[0-9]*"):
        try:
            stat = (entry / "stat").read_text()
            fields = stat[stat.rfind(")") + 2:].split()
            if int(fields[2]) != pgid:  # pgrp is field 5, index 2 here
                continue
            for line in (entry / "status").read_text().splitlines():
                if line.startswith("VmRSS:"):
                    total_kib += float(line.split()[1])
                    break
        except Exception:
            continue
    return total_kib / (1024.0 * 1024.0)


def _wait_memory_floor(cls: str, need_gib: float, need_source: str,
                       poll_s: float) -> tuple[float, bool]:
    """Wait until the floor admits this job; (waited_s, ever_waited).

    Observable like deferral: each changed verdict is printed with the
    live numbers, and the poll re-reads the file, so an operator's
    floor change reaches waiters without a re-queue. A transient
    meminfo read/parse error is 'not admitted this poll' (logged, kept
    waiting): a queued gate is never killed by one torn read. Only an
    error on every poll for the persistence window refuses, cleanly,
    via _MemoryFloorRefused. (A malformed floor CONFIG still refuses
    at once, at start, before any queueing.)"""
    waited_from = time.time()
    noted: object = None
    ever = False
    error_since: float | None = None
    error_noted: str | None = None
    while True:
        try:
            verdict = memory_verdict(cls, need_gib)
        except Exception as exc:
            if error_since is None:
                error_since = time.time()
            message = str(exc)
            if message != error_noted:
                print(f"gate: memory-floor: cannot read the floor this poll ({message}); "
                      "treating as not admitted and continuing to wait (#2062)", flush=True)
                error_noted = message
            if time.time() - error_since > _memory_error_persist_s():
                raise _MemoryFloorRefused(message) from exc
            time.sleep(poll_s)
            continue
        if error_since is not None:
            print("gate: memory floor readable again; resuming the floor wait (#2062)",
                  flush=True)
            error_since = None
            error_noted = None
        if verdict.get("never_admissible"):
            # A need above MemTotal - floor can never fit: waiting
            # would be forever (and floor time has no timeout). Admit
            # with the warning loud in the log instead.
            print(f"gate: warning: memory need {need_gib:g} GiB ({need_source}, class={cls}) "
                  f"exceeds MemTotal {verdict['mem_total_gib']} GiB minus the "
                  f"{verdict['floor_gib']} GiB floor and can never be admitted; "
                  "starting anyway rather than wait forever (#2062)", flush=True)
            return time.time() - waited_from, ever
        if verdict["admit"]:
            if ever:
                print("gate: memory floor admits this gate; continuing (#2062)", flush=True)
            return time.time() - waited_from, ever
        ever = True
        key = (verdict["mem_available_gib"], verdict["floor_gib"])
        if key != noted:
            print(f"gate: memory-floor: waiting: MemAvailable={verdict['mem_available_gib']} GiB "
                  f"- need {need_gib:g} GiB ({need_source}, class={cls}) would leave the host "
                  f"below its {verdict['floor_gib']} GiB floor ({verdict['source']}); "
                  "this gate starts when memory frees (#2062)", flush=True)
            noted = key
        time.sleep(poll_s)


#: The single host pool file every disk client reads (#3485), beside the
#: memory floor. Absent means disk admission isn't enabled; present but
#: malformed refuses every start by name. Required numbers in it have no
#: code defaults, here or in the core reader.
DEFAULT_DISK_POOLS_CONFIG = Path("~/.local/etc/host-limits/disk-pools.toml")

_DISK_POOL_MODULE: ModuleType | None = None

#: How long any locked pool verb may wait for the flock (#3485). The
#: grant calls reserve and commit under this gate's admission lock, and
#: the run-record failure path releases under it too, so the core's own
#: 120 seconds would freeze gates no pool even matches. A brief wait
#: turns contention into disk_waiting instead, and the next poll asks
#: again.
DISK_POOL_LOCK_TIMEOUT_S = 0.25


def _disk_pool_file_path() -> Path:
    return Path(os.environ.get("DISK_POOLS_CONFIG")
                or DEFAULT_DISK_POOLS_CONFIG).expanduser()


def _disk_pool_file_present() -> bool:
    """One lstat: whether disk admission is enabled at all (#3485). A
    dangling symlink stands there as surely as a file does — following
    it would read an operator's broken rollout as absence and run
    inert over it — and a path that can't be read for a reason other
    than absence counts as present for the same reason."""
    try:
        _disk_pool_file_path().lstat()
    except FileNotFoundError:
        return False
    except OSError:
        return True
    return True


def _load_disk_pool_file(module: ModuleType) -> object | None:
    """The core's pool file, with absence told apart from a broken name
    (#3485): the core stats through symlinks, so a dangling link comes
    back as no file, and the gate refuses that by name instead."""
    pool_file: object | None = module.load_pool_file()
    if pool_file is None and _disk_pool_file_present():
        raise RuntimeError(
            f"disk-pool-file-malformed: {_disk_pool_file_path()} stands there "
            "but holds no readable pool file (a dangling symlink reads this "
            "way); fix the name or remove it, since admission won't run "
            "inert over a broken rollout (#3485)")
    return pool_file


def _pool_admission() -> ModuleType:
    """py/wrkslots/pooladmission.py, imported once and only when a pool
    file exists (#3485): a host without pools never pays for the package,
    and a checkout copied without it still gates where no file asks for
    disk admission."""
    global _DISK_POOL_MODULE
    if _DISK_POOL_MODULE is not None:
        return _DISK_POOL_MODULE
    import importlib
    py_dir = str(Path(__file__).resolve().parents[1] / "py")
    if py_dir not in sys.path:
        sys.path.insert(0, py_dir)
    _DISK_POOL_MODULE = importlib.import_module("wrkslots.pooladmission")
    return _DISK_POOL_MODULE



def _disk_waiting(data: dict[str, object]) -> list[str]:
    value = data.get("disk_waiting")
    return [str(item) for item in value] if isinstance(value, list) else []


def _disk_need(data: dict[str, object]) -> int:
    """A ticket's declared need, or 0 when it declares none an older
    client would write, a nested exemption, or a value no reservation
    could carry."""
    value = data.get("disk_need_bytes")
    if isinstance(value, int) and not isinstance(value, bool) and value > 0:
        return value
    return 0


def _disk_blocker_name(text: str) -> str:
    """The refusal's name, apart from its arithmetic: the numbers move
    as the host does, so logging and the ledger key on the name and keep
    the first full text, while the ticket always carries the current
    blockers whole."""
    name, sep, _rest = text.partition(":")
    return name.strip() if sep and name.strip() else text[:80]


def _disk_parent_held(parent: dict[str, object] | None) -> bool:
    """Whether a live parent's run already holds a pool's bytes, itself
    or through an ancestor it rode (#3485)."""
    return bool(parent is not None and parent.get("disk_pool_id")
                and (parent.get("disk_reservation_id") or parent.get("disk_exempt")))


def _disk_exempt_fields(parent: dict[str, object]) -> dict[str, object]:
    """A nested gate's fields under its parent's reservation (#3485).
    The pool, control directory and digest are the parent's, never a
    fresh reading's: those name the ledger that actually sold the
    bytes, which is also what a grandchild has to inherit."""
    pool_id = str(parent.get("disk_pool_id"))
    return {
        "disk_pool_id": pool_id,
        "disk_pool_kind": parent.get("disk_pool_kind") or "ledger-only",
        "disk_control_dir": parent.get("disk_control_dir"),
        "disk_pool_file_sha256": parent.get("disk_pool_file_sha256"),
        "disk_need_bytes": 0,
        "disk_need_source": "nested gate; the live parent run holds the reservation",
        "disk_operation_id": None,
        "disk_waiting": [],
        "disk_reservation_id": None,
        "disk_exempt": (
            f"nested gate of live parent {parent.get('id')}, whose run already "
            f"holds pool {pool_id}'s reservation"),
    }


def _disk_declaration(
    cls: str, explicit_need: object, parent: dict[str, object] | None,
    *, announce: bool = True,
) -> tuple[dict[str, object] | None, str | None]:
    """This gate's disk fields for its ticket, or a refusal (#3485).

    (None, None) is inert — no pool file, or no pool whose gate_roots
    match this cwd — and the ticket then carries no disk field at all.
    A malformed file, an ambiguous match, a backed pool, a missing class
    need or a need no empty pool could satisfy refuses by name here, so
    nobody queues behind a gate that can never start. The caller asks
    twice — once before anything expensive runs, and again immediately
    before the enqueue, which is the answer the ticket carries — so a
    pool that appears during deferral or the preflight still judges the
    gate, exactly as a rollout expects. `parent` is a live parent's run
    record when there is one; a parent already holding a pool's
    reservation exempts the nested gate from that pool, and a pool file
    that's gone, malformed or no longer matching can't kill the phase
    either, because the running gate it belongs to was already admitted
    and its bytes still stand in that ledger."""
    if explicit_need is not None and (
            not isinstance(explicit_need, int) or isinstance(explicit_need, bool)
            or explicit_need <= 0):
        return None, (f"--disk-need-bytes must be a positive byte count, "
                      f"not {explicit_need!r} (#3485)")
    held = parent if parent is not None and _disk_parent_held(parent) else None
    if not _disk_pool_file_present():
        if held is not None:
            return _disk_exempt_fields(held), None
        if announce and explicit_need is not None:
            print(f"gate: disk admission is off ({_disk_pool_file_path()} absent), "
                  f"so --disk-need-bytes {explicit_need} reserves nothing (#3485)",
                  flush=True)
        return None, None
    try:
        module = _pool_admission()
        pool_file = _load_disk_pool_file(module)
        if pool_file is None:
            # The file went away between the lstat and the read.
            return (_disk_exempt_fields(held), None) if held is not None else (None, None)
        pool = module.find_gate_pool(pool_file, Path.cwd())
    except Exception as exc:
        if held is not None:
            if announce:
                print(f"gate: warning: the disk pool file can't be judged now "
                      f"({exc}), but this nested gate's live parent already "
                      f"holds pool {held.get('disk_pool_id')}'s bytes, so the "
                      "phase runs under that reservation (#3485)", flush=True)
            return _disk_exempt_fields(held), None
        return None, str(exc) or exc.__class__.__name__
    if pool is None:
        if held is not None:
            return _disk_exempt_fields(held), None
        if announce and explicit_need is not None:
            print(f"gate: no disk pool matches {Path.cwd()} in "
                  f"{_disk_pool_file_path()}, so --disk-need-bytes "
                  f"{explicit_need} reserves nothing (#3485)", flush=True)
        return None, None
    pool_id = str(pool.id)
    kind = str(pool.kind)
    if held is not None and held.get("disk_pool_id") == pool_id:
        return _disk_exempt_fields(held), None
    fields: dict[str, object] = {
        "disk_pool_id": pool_id,
        "disk_pool_kind": kind,
        # The ledger's home, frozen with the declaration: a pool file
        # edit that moves control_dir under a queued ticket would
        # otherwise sell the same budget twice, once per directory.
        "disk_control_dir": str(pool.control_dir),
        "disk_pool_file_sha256": str(pool.source_sha256),
        "disk_need_bytes": 0,
        "disk_need_source": None,
        "disk_operation_id": None,
        "disk_waiting": [],
        "disk_reservation_id": None,
        "disk_exempt": None,
    }
    if kind != "ledger-only":
        return None, (
            f"reservation-backed-evidence-unavailable: gate pool {pool_id} is "
            f"{kind}, and gate.py has no backed image lifecycle or qgroup "
            "evidence to admit a gate against it; point gate_roots at a "
            "ledger-only pool, or leave this gate's cwd out of the backed "
            "pool until that lifecycle exists (#3485)")
    classes = pool.gate_classes
    class_need = classes.get(cls) if callable(getattr(classes, "get", None)) else None
    if not isinstance(class_need, int) or isinstance(class_need, bool) or class_need <= 0:
        return None, (
            f"disk-pool-gate-class-missing: pool {pool_id} (ledger-only) matches "
            f"this gate's cwd but its gate_classes table names no positive "
            f"{cls!r} need in {_disk_pool_file_path()}; required numbers have "
            "no code defaults, so the host file has to state it (#3485)")
    need = class_need
    source = f"pool {pool_id} gate_classes.{cls}"
    if isinstance(explicit_need, int) and explicit_need > class_need:
        need = explicit_need
        source = f"--disk-need-bytes (class floor {class_need} from pool {pool_id})"
    elif isinstance(explicit_need, int):
        source = (f"pool {pool_id} gate_classes.{cls} "
                  f"(--disk-need-bytes {explicit_need} can't lower the class floor)")
    try:
        never = module.never_admissible(pool, need)
    except Exception as exc:
        return None, str(exc) or exc.__class__.__name__
    if never:
        return None, str(never)
    fields["disk_need_bytes"] = need
    fields["disk_need_source"] = source
    # Stable across every grant attempt, so a reserve whose answer was
    # lost (or a crash between the sidecar and the run record) resumes
    # the same reservation instead of selling the bytes twice.
    fields["disk_operation_id"] = uuid.uuid4().hex
    return fields, None


def _print_disk_declaration(disk: dict[str, object] | None) -> None:
    """Say what the ticket is about to declare (#3485), where a pool
    matched it; an inert gate says nothing here."""
    if disk is None:
        return
    if disk.get("disk_exempt"):
        print(f"gate: disk admission: {disk['disk_exempt']}; this nested "
              "gate reserves nothing again (#3485)", flush=True)
    else:
        print(f"gate: disk admission: pool {disk['disk_pool_id']} "
              f"({disk['disk_pool_kind']}), need {disk['disk_need_bytes']} bytes "
              f"({disk['disk_need_source']}); the bytes are reserved at the "
              "grant, not while this gate queues (#3485)", flush=True)


def _disk_row_fields(
    disk: dict[str, object] | None, waiting: list[str], wait_s: float,
    reservation_id: str | None = None, release_error: str | None = None,
) -> dict[str, object]:
    """The additive disk fields history and the ledger carry (#3485):
    nulls and an empty wait where no pool matched, which an older reader
    ignores and a newer one can tell from a pool that admitted at once."""
    disk = disk or {}
    return {
        "disk_waiting": list(waiting),
        "disk_wait_s": round(wait_s, 2),
        "disk_pool_id": disk.get("disk_pool_id"),
        "disk_pool_kind": disk.get("disk_pool_kind"),
        "disk_need_bytes": disk.get("disk_need_bytes"),
        "disk_need_source": disk.get("disk_need_source"),
        "disk_reservation_id": reservation_id,
        "disk_exempt": disk.get("disk_exempt"),
        "disk_release_error": release_error,
    }


def _disk_wait_total(wait_s: float, began: float | None, now: float) -> float:
    """Disk time so far, the segment still running included (#3485): a
    disk-waiting gate's defer reload, systemctl probes and memory
    verdict are part of its disk wait until another wait takes over, so
    they can't spend --wait-timeout a poll at a time."""
    return wait_s if began is None else wait_s + max(0.0, now - began)


def _wait_timeout_exceeded(
    wait_timeout: float, queued_at: float, now: float,
    defer_wait_s: float, memory_wait_s: float, disk_wait_s: float,
) -> bool:
    """Whether queueing alone outlasted --wait-timeout: deferral (#1406),
    the memory floor (#2062) and disk admission (#3485) can each wait on
    a host that isn't ready, and none of that time is the queue's."""
    return bool(wait_timeout) and (
        now - queued_at - defer_wait_s - memory_wait_s - disk_wait_s > wait_timeout)


def active_defer_units(
    patterns: tuple[str, ...], excludes: tuple[str, ...] = ()
) -> tuple[list[str], str | None]:
    """User units matching any of `patterns` that are active right now,
    minus any name matching `excludes`, and a problem string when the
    probe itself failed (#1406, #1489). The probe is the manual check
    this feature automates, resolved on PATH so tests stub it, once per
    pattern: `systemctl --user list-units --no-legend '<pattern>'
    --state=active` — so matching is against active user units only, and
    an excluded name never defers even when a broad pattern catches it.
    A failed probe reports no units with the problem, so the caller
    warns and proceeds rather than wait forever on a broken probe."""

    if not patterns:
        return [], None
    systemctl = shutil.which("systemctl")
    if systemctl is None:
        return [], "systemctl not found on PATH; cannot check defer units"
    found: set[str] = set()
    for pattern in patterns:
        try:
            done = subprocess.run(
                [systemctl, "--user", "list-units", "--no-legend", pattern, "--state=active"],
                capture_output=True, text=True, timeout=30, check=False,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            return [], f"systemctl defer probe failed: {exc}"
        if done.returncode != 0:
            detail = (done.stderr or done.stdout).strip().splitlines()
            return [], f"systemctl defer probe exited {done.returncode}" + (
                f": {detail[0]}" if detail else ""
            )
        for line in done.stdout.splitlines():
            fields = line.split()
            if fields:
                found.add(fields[0].lstrip("●").strip())
    return sorted(
        unit for unit in found
        if not any(fnmatch.fnmatchcase(unit, glob) for glob in excludes)
    ), None


def defer_now() -> dt.datetime:
    """Now for hold windows, or the $GATE_DEFER_NOW test override (ISO 8601)."""

    raw = os.environ.get("GATE_DEFER_NOW")
    if not raw:
        return dt.datetime.now(dt.timezone.utc)
    try:
        parsed = dt.datetime.fromisoformat(raw.replace("Z", "+00:00"))
    except ValueError as exc:
        raise DeferConfigError(f"GATE_DEFER_NOW is not an ISO 8601 time: {raw!r}") from exc
    if parsed.tzinfo is None:
        raise DeferConfigError(f"GATE_DEFER_NOW must carry a time zone: {raw!r}")
    return parsed


def _parse_hold_timestamp(text: str) -> dt.datetime:
    parsed = dt.datetime.fromisoformat(text.strip().replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("timestamp carries no time zone")
    return parsed


def measurement_owner() -> str:
    """This gate run's declared measurement owner (#1521):
    $GATE_MEASUREMENT_OWNER, matched against a hold's `owner`."""

    return os.environ.get("GATE_MEASUREMENT_OWNER", "").strip()


@dataclasses.dataclass(frozen=True)
class HoldFinding:
    """One evaluated measurement hold (#1521): `status` is active,
    exempt, expired, ended, malformed, missing-marker or inactive;
    `blocker` is the deferral label when it defers, else None."""

    name: str
    path: str
    status: str
    owner: str = ""
    reason: str = ""
    detail: str = ""
    remaining_seconds: float | None = None
    blocker: str | None = None


def _hold_expiry(started: dt.datetime, cap: float) -> dt.datetime:
    """started + cap, clamped at the last representable time (#1521):
    a far-future start is inactive or missing-marker, never an
    OverflowError."""
    try:
        return started + dt.timedelta(seconds=cap)
    except OverflowError:
        return dt.datetime.max.replace(tzinfo=started.tzinfo)


def _evaluate_hold(
    declaration: Path, now: dt.datetime, *, shared: bool,
    owner_wanted: str, relative_base: Path,
) -> HoldFinding | None:
    """The finding for one declaration, or None when it vanished between
    the listing and the read (a hold being removed). Declarations are read
    without a lock, so one caught mid-write is re-read until whole (#1954);
    one that stays unusable is malformed and defers."""
    name = declaration.stem
    try:
        loaded, why = read_state_json(declaration, settle=True)
        if loaded is None and why is None:
            return None
        if loaded is None:
            raise ValueError(f"declaration is {why}")
        raw = loaded
        if shared:
            version = raw.get("schema_version")
            if isinstance(version, bool) or version != 1:
                raise ValueError("schema_version must be 1")
        status_raw = raw.get("marker_file", raw.get("status_file"))
        if not isinstance(status_raw, str) or not status_raw:
            raise ValueError("marker_file must name a file")
        cap_raw = raw.get("max_hold_seconds")
        if isinstance(cap_raw, bool) or not isinstance(cap_raw, (int, float)):
            raise ValueError("max_hold_seconds must be a positive number")
        try:
            cap = float(cap_raw)
        except OverflowError:
            cap = math.inf  # a huge integer: invalid below, like 1e999
        if not math.isfinite(cap) or not 0 < cap <= MAX_HOLD_SECONDS:
            raise ValueError(
                "max_hold_seconds must be finite, positive and at most "
                f"{int(MAX_HOLD_SECONDS)}")
        owner_raw = raw.get("owner", "")
        if not isinstance(owner_raw, str):
            raise ValueError("owner must be a string")
        reason_raw = raw.get("reason", "")
        if not isinstance(reason_raw, str):
            raise ValueError("reason must be a string")
        json_started: dt.datetime | None = None
        started_raw = raw.get("started_at")
        if started_raw is not None:
            if not isinstance(started_raw, str) or not started_raw:
                raise ValueError("started_at must be an ISO 8601 string")
            json_started = _parse_hold_timestamp(started_raw)
        elif shared:
            raise ValueError("started_at must be an ISO 8601 string")
    except (OSError, ValueError) as exc:
        label = f"hold declaration {declaration}: {exc}"
        return HoldFinding(name, str(declaration), "malformed",
                           detail=str(exc), blocker=label)
    owner, reason = owner_raw.strip(), reason_raw.strip()
    status_path = Path(status_raw).expanduser()
    if not status_path.is_absolute():
        status_path = relative_base / status_path
    started = json_started
    ended = False
    try:
        lines = status_path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError as exc:
        expiry = _hold_expiry(started, cap) if started is not None else None
        if expiry is not None and now >= expiry:
            return HoldFinding(name, str(declaration), "expired", owner, reason,
                               detail=f"marker file {status_path} missing and cap passed at "
                                      f"{expiry:%Y-%m-%dT%H:%M:%SZ}")
        label = f"hold {name}: status file {status_path} unreadable: {exc}"
        return HoldFinding(name, str(declaration), "missing-marker", owner, reason,
                           detail=str(exc), blocker=label)
    window_started: dt.datetime | None = None
    in_force = False
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("WINDOW-START"):
            try:
                window_started = _parse_hold_timestamp(stripped[len("WINDOW-START"):])
                in_force = True
                ended = False
            except ValueError as exc:
                detail = f"status file {status_path}: bad WINDOW-START line {stripped!r}: {exc}"
                return HoldFinding(name, str(declaration), "malformed", owner, reason,
                                   detail=detail, blocker=f"hold {name}: {detail}")
        elif stripped.startswith("WINDOW-END"):
            in_force = False
            ended = window_started is not None or started is not None
    if window_started is not None:
        started = window_started
    if ended and not in_force:
        return HoldFinding(name, str(declaration), "ended", owner, reason)
    if started is None:
        return HoldFinding(name, str(declaration), "inactive", owner, reason)
    expiry = _hold_expiry(started, cap)
    if now >= expiry:
        return HoldFinding(name, str(declaration), "expired", owner, reason,
                           detail=f"cap passed at {expiry:%Y-%m-%dT%H:%M:%SZ}")
    if started > now:
        return HoldFinding(name, str(declaration), "inactive", owner, reason)
    # A legacy hold is in force only inside its WINDOW window; a shared
    # (structured) hold is in force from started_at until its cap.
    if not shared and window_started is not None and not in_force:
        return HoldFinding(name, str(declaration), "inactive", owner, reason)
    if not shared and json_started is None and window_started is None:
        return HoldFinding(name, str(declaration), "inactive", owner, reason)
    remaining = (expiry - now).total_seconds()
    if owner_wanted and owner and owner == owner_wanted:
        return HoldFinding(name, str(declaration), "exempt", owner, reason,
                           remaining_seconds=remaining)
    label = f"hold {name} ({status_path}) until {expiry:%Y-%m-%dT%H:%M:%SZ}"
    if owner:
        label += f" owner {owner}"
    if reason:
        label += f" reason {reason}"
    label += f" {int(remaining)}s remaining"
    return HoldFinding(name, str(declaration), "active", owner, reason,
                       remaining_seconds=remaining, blocker=label)


def evaluate_measurement_holds(
    holds_dir: str, now: dt.datetime, holds_root: str = "", *, shared: bool = False,
    measurement_owner: str | None = None,
) -> tuple[list[str], list[HoldFinding]]:
    """Blockers and per-hold findings in `holds_dir` (#1406, #1521).

    The legacy contract: `<name>.json` naming `marker_file` (or
    `status_file`) and `max_hold_seconds`; in force from the marker's
    last `WINDOW-START <UTC>` until a later `WINDOW-END`, capped at
    `max_hold_seconds`. The shared contract (#1521, `shared=True`) also
    requires `schema_version` and `started_at`, and is in force from
    `started_at` until its cap. A relative marker resolves against
    `holds_root` when set, else the holds directory. Fail closed:
    malformed declarations and (with a future end) missing markers
    defer; expired holds never defer. An empty or absent directory
    holds no holds."""

    if not holds_dir:
        return [], []
    root = Path(holds_dir).expanduser()
    if not root.is_dir():
        return [], []
    relative_base = Path(holds_root).expanduser() if holds_root else root
    owner_wanted = (os.environ.get("GATE_MEASUREMENT_OWNER", "").strip()
                    if measurement_owner is None else measurement_owner.strip())
    findings = [
        finding for finding in (
            _evaluate_hold(declaration, now, shared=shared,
                           owner_wanted=owner_wanted, relative_base=relative_base)
            for declaration in sorted(root.glob("*.json")))
        if finding is not None
    ]
    return [f.blocker for f in findings if f.blocker is not None], findings


def measurement_hold_blockers(
    holds_dir: str, now: dt.datetime, holds_root: str = ""
) -> list[str]:
    """Active measurement-hold blockers in `holds_dir` (#1406)."""

    blockers, _findings = evaluate_measurement_holds(holds_dir, now, holds_root)
    return blockers


def hold_report_state_path() -> Path:
    """Where hold reports are remembered (#1521):
    $GATE_DEFER_HOLD_REPORT_STATE, else the per-user state file."""

    raw = os.environ.get("GATE_DEFER_HOLD_REPORT_STATE", "")
    return Path(raw).expanduser() if raw.strip() else DEFAULT_HOLD_REPORT_STATE.expanduser()


def due_hold_reports(
    findings: list[HoldFinding], now: dt.datetime, state_path: Path
) -> list[str]:
    """Report lines due for `findings` (#1521): an expired hold once
    ever, a malformed or marker-missing hold once an hour. The state
    file remembers what was reported; injected `now` decides due-ness."""

    reportable = [f for f in findings if f.status in ("expired", "malformed", "missing-marker")]
    if not reportable:
        return []
    # Concurrent gates read and rewrite this file without a lock; a torn
    # read would erase what it remembers when written back (#1954).
    remembered, why = read_state_json(state_path, settle=True)
    if why is not None:
        _state_note(state_path, why, "started afresh from")
    state: dict[str, object] = remembered if remembered is not None else {}
    lines: list[str] = []
    changed = False
    for finding in reportable:
        key = f"{finding.status}:{finding.path}:{finding.detail}"
        last_raw = state.get(key)
        last: dt.datetime | None = None
        if isinstance(last_raw, str):
            try:
                last = _parse_hold_timestamp(last_raw)
            except ValueError:
                last = None
        due = last is None or (
            finding.status != "expired"
            and (now - last).total_seconds() >= HOLD_REPORT_REPEAT_S
        )
        if not due:
            continue
        detail = f": {finding.detail}" if finding.detail else ""
        lines.append(f"gate: hold report: {finding.status} hold {finding.name} "
                     f"({finding.path}){detail}; owner should clean it up (#1521)")
        state[key] = now.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        changed = True
    if changed:
        try:
            state_path.parent.mkdir(parents=True, exist_ok=True)
            write_state_atomic(state_path, json.dumps(state, sort_keys=True) + "\n")
        except OSError as exc:
            print(f"gate: warning: cannot write hold report state {state_path}: {exc}",
                  file=sys.stderr, flush=True)
    return lines


def report_hold_findings(
    findings: list[HoldFinding], now: dt.datetime, settings: DeferSettings
) -> list[HoldFinding]:
    """Emit due hold reports to stderr (#1521) and return `findings`."""

    for line in due_hold_reports(findings, now, hold_report_state_path()):
        print(line, file=sys.stderr, flush=True)
    return findings


def defer_hold_findings(
    settings: DeferSettings, now: dt.datetime
) -> list[HoldFinding]:
    """Every hold finding across both hold directories (#1521)."""

    _b1, legacy = evaluate_measurement_holds(settings.holds_dir, now, settings.holds_root)
    _b2, shared = evaluate_measurement_holds(
        settings.shared_holds_dir, now, settings.holds_root, shared=True)
    return legacy + shared


def quiet_command_blocker(command: str) -> str | None:
    """The quiet-command blocker (#1406), or None when it is OK to run:
    the host-configured command exits 0 only when the host is quiet. Fail
    closed: any other exit, or a command that cannot run, defers."""

    if not command:
        return None
    try:
        done = subprocess.run(
            ["/bin/sh", "-c", command], capture_output=True, text=True,
            timeout=30, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return f"quiet command {command!r} could not run: {exc}"
    if done.returncode == 0:
        return None
    return f"quiet command {command!r} exited {done.returncode}"


def defer_signals(
    settings: DeferSettings, now: dt.datetime
) -> tuple[list[str], list[str], str | None, str | None]:
    """The three deferral signals under `settings`, kept apart (#1489):
    active unit names, measurement-hold labels, the quiet-command label
    (which names its exit code), and a probe problem when systemctl
    itself failed (reported, not a blocker)."""

    units, problem = active_defer_units(settings.patterns, settings.excludes)
    legacy_blockers, legacy_findings = evaluate_measurement_holds(
        settings.holds_dir, now, settings.holds_root)
    shared_blockers, shared_findings = evaluate_measurement_holds(
        settings.shared_holds_dir, now, settings.holds_root, shared=True)
    report_hold_findings(legacy_findings + shared_findings, now, settings)
    holds = legacy_blockers + shared_blockers
    quiet = quiet_command_blocker(settings.quiet_command)
    return units, holds, quiet, problem


def defer_blockers(
    settings: DeferSettings, now: dt.datetime
) -> tuple[list[str], str | None]:
    """Every deferral blocker in force under `settings` (#1406), and a
    probe problem when systemctl itself failed (reported, not a blocker:
    the gate warns and proceeds rather than wait forever on a broken
    probe). Labels are what `status` and the ticket record."""

    units, holds, quiet, problem = defer_signals(settings, now)
    blockers = list(units) + holds
    if quiet is not None:
        blockers.append(quiet)
    return blockers, problem


def observe_log_path(settings: DeferSettings) -> Path:
    """Where observe mode records would-have-deferred checks (#1489):
    `defer_observe_log` in the host file, else the per-user state log."""
    if settings.observe_log:
        return Path(settings.observe_log).expanduser()
    return DEFAULT_DEFER_OBSERVE_LOG.expanduser()


def record_observe(
    settings: DeferSettings, gate_id: str, now: dt.datetime
) -> tuple[list[str], str | None]:
    """One observe-mode check (#1489): evaluate the signals once, and
    when any would defer in enforce mode append one JSON line naming
    the time (UTC), the gate, and which signal fired (unit names, hold
    labels, the quiet-command result). Returns the blockers and a probe
    problem, like `defer_blockers`. A log that cannot be written warns
    on stdout and never blocks the gate: observe mode must not become a
    new way to stop work."""

    units, holds, quiet, problem = defer_signals(settings, now)
    blockers = list(units) + holds + ([quiet] if quiet is not None else [])
    if not blockers:
        return blockers, problem
    record = {
        "time": now.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "gate_id": gate_id,
        "mode": "observe",
        "units": units,
        "holds": holds,
        "quiet": quiet,
        "blockers": blockers,
    }
    path = observe_log_path(settings)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(record, sort_keys=True) + "\n")
    except OSError as exc:
        print(f"gate: warning: cannot write defer observe log {path}: {exc}", flush=True)
    return blockers, problem


def _defer_applies(settings: DeferSettings, priority: str | None) -> bool:
    """Whether a gate with this priority defers under `settings` (#1406):
    any configured signal applies, and owner priority defers too, unless
    the host file sets owner_defers = false."""

    configured = bool(settings.patterns or settings.holds_dir
                      or settings.shared_holds_dir or settings.quiet_command)
    return configured and (priority != "owner" or settings.owner_defers)


def _is_owner_ticket(data: dict[str, object]) -> bool:
    return data.get("priority") == "owner" and not _is_interleave_marked(data)


def _tier(data: dict[str, object]) -> int:
    """Grant tier of a ticket: -1 the interleave-selected oldest
    non-owner ticket (#1219, an in-memory mark the ordering function
    sets, never written to a ticket file), 0 owner priority (#1180),
    1 rerun-marked (an explicit --rerun or a phase-priority mark,
    #1146), 2 ordinary. Any priority value other than "owner" reads as
    ordinary, so a ticket from a client that writes a value this build
    does not know degrades to FIFO instead of crashing a waiter."""
    if data.get("interleave_selected"):
        return -1
    if _is_owner_ticket(data):
        return 0
    return 1 if data.get("rerun") else 2


class Admission:
    def __init__(self, root: Path, slots: int) -> None:
        root = settle_admission_root(root)
        self.root = root
        self.slots = slots
        self._slots_problem: str | None = None
        (root / "queue").mkdir(parents=True, exist_ok=True)
        (root / "runs").mkdir(parents=True, exist_ok=True)
        (root / "deferred").mkdir(parents=True, exist_ok=True)
        self._lock = (root / "admission.lock").open("a+")
        # Whether this process holds the admission lock: a reader holding it
        # never meets a write in progress (#1954).
        self._held = False
        # Disk reservations this process took at grant (#3485), by run id:
        # the pool as judged at that grant, so the release lands in the
        # ledger that sold the bytes even if the pool file moves mid-run.
        self._disk_grants: dict[str, tuple[object, str]] = {}
        # What the last try_grant's disk reserve refused on, for the queue
        # loop's wait accounting; the ticket carries the same current
        # blockers for every other reader.
        self._last_disk_waiting: list[str] = []

    def _locked(self) -> None:
        # #2390: a lock file replaced under an open descriptor (the admission directory moved)
        # would leave this process locking an inode nobody else locks; reopen by path until the
        # locked descriptor is the path's file.
        while True:
            fcntl.flock(self._lock, fcntl.LOCK_EX)
            try:
                current = os.stat(self.root / "admission.lock").st_ino
            except OSError:
                current = None
            if current == os.fstat(self._lock.fileno()).st_ino:
                self._held = True
                return
            fcntl.flock(self._lock, fcntl.LOCK_UN)
            self._lock.close()
            self._lock = (self.root / "admission.lock").open("a+")

    def _unlocked(self) -> None:
        self._held = False
        fcntl.flock(self._lock, fcntl.LOCK_UN)

    @staticmethod
    def _read(path: Path) -> dict[str, object] | None:
        """One state file read once, or None (absent or unusable); for a
        caller holding the admission lock."""
        return read_state_json(path, settle=False)[0]

    def entry(self, path: Path) -> dict[str, object] | None:
        """One queue, run or deferred file, or None. Without the admission
        lock an empty or partial body is re-read until it is whole (#1954);
        a file still unusable is left out of this pass with a note."""
        data, why = read_state_json(path, settle=not self._held)
        if why is not None:
            _state_note(path, why, "left out of this pass:")
        return data

    def effective_slots(self) -> int:
        """This waiter's --slots, lowered to the host cap when one is set."""
        cap, problem = host_slot_cap()
        if problem and problem != self._slots_problem:
            print(f"gate: {problem}", flush=True)
        self._slots_problem = problem
        return self.slots if cap is None else min(self.slots, cap)

    def _reap(self) -> None:
        _reap_state_temps(self.root)
        for folder in ("queue", "runs", "deferred"):
            _reap_state_temps(self.root / folder)
            for path in (self.root / folder).glob("*.json"):
                # Under the lock a torn body (empty, or partial JSON) is an
                # interrupted write that will never finish (#1954): removed,
                # and said so. A file this process could not read (out of
                # descriptors, an I/O error) may be a live gate's record, and
                # whole JSON of another shape is no interrupted write: both
                # are kept, with a note; an unusable runs/ record blocks
                # every grant until it reads again (#2660).
                data, why = read_state_json(path, settle=False)
                if data is None:
                    if why in (STATE_EMPTY, STATE_PARTIAL):
                        _state_note(path, why, "removed")
                        path.unlink(missing_ok=True)
                    elif why is not None:
                        _state_note(path, why, "kept (not an interrupted write):")
                elif not _alive(data.get("pid")):
                    path.unlink(missing_ok=True)
                elif folder == "queue" and _is_stale_disabled_phase(data):
                    # A stale phase must not run (owner reply 346), and
                    # dropping it here is what stops a legacy waiter —
                    # whose sort knows no owner tier — from granting it
                    # ahead of an owner ticket.
                    path.unlink(missing_ok=True)
                    self.record({
                        "kind": "stale-disabled-phase", "id": data.get("id"),
                        "selected": _selected_steps(_command_list(data)),
                        "reaped_at": time.time(),
                    })

    def _trailing_owner_admissions(self) -> int:
        """Consecutive genuine-owner admissions at the tail of the
        admission record (#1219): current runs plus finished history,
        by started_at, each admission counted once. An interleave-
        marked admission is a normal admission and breaks the streak."""
        by_id: dict[str, tuple[float, bool]] = {}
        for data in [*self.runs(), *self.history()]:
            started = data.get("started_at")
            if not isinstance(started, (int, float)) or isinstance(started, bool):
                continue
            by_id[str(data.get("id"))] = (float(started), _is_owner_ticket(data))
        count = 0
        for _started, owner in sorted(by_id.values(), reverse=True):
            if not owner:
                break
            count += 1
        return count

    def tickets(self) -> list[tuple[Path, dict[str, object]]]:
        """Queued tickets in grant order: owner tier, then reruns, then
        FIFO — except that after `interleave_after()` consecutive owner
        admissions the oldest waiting non-owner ticket sorts first for
        the next grant (#1219, marked only in memory as
        `interleave_selected`; no ticket file is rewritten). Filename
        order is enqueue order, so the stable tier sort keeps arrival
        order inside each tier. A ticket written before the priority
        fields existed reads as ordinary."""
        out = []
        for path in sorted((self.root / "queue").glob("*.json")):
            data = self.entry(path)
            if data is not None:
                out.append((path, data))
        non_owners = [item for item in out if not _is_owner_ticket(item[1])]
        threshold, _source = interleave_after()
        if non_owners and self._trailing_owner_admissions() >= threshold:
            oldest = min(non_owners, key=lambda item: (
                _float_or(item[1].get("queued_at"), 0.0), item[0].name))
            oldest[1]["interleave_selected"] = True
        # #2085 fair lane: the single oldest rerun queued past the
        # promotion age is marked (in memory only, like the interleave
        # mark); grant_blockers lets it take a free slot ahead of the
        # ordinary tickets queued before it. One mark per tickets()
        # call means one promotion per slot-free cycle.
        promote_s, _promote_source = rerun_promote_after_s()
        now = time.time()
        aged = [item for item in out
                if item[1].get("rerun") and not _is_owner_ticket(item[1])
                and now - _float_or(item[1].get("queued_at"), now) >= promote_s]
        if aged:
            oldest_rerun = min(aged, key=lambda item: (
                _float_or(item[1].get("queued_at"), 0.0), item[0].name))
            oldest_rerun[1]["rerun_promoted"] = True
        out.sort(key=lambda item: _tier(item[1]))
        return out

    def runs(self) -> list[dict[str, object]]:
        """The readable run records. A grant decides from one snapshot of
        both these and the unusable ones (run_records, #2660)."""
        if not self._held:
            out = []
            for path in sorted((self.root / "runs").glob("*.json")):
                data = self.entry(path)
                if data is not None:
                    out.append(data)
            return out
        return self.run_records()[0]

    def run_records(self) -> tuple[list[dict[str, object]], list[tuple[Path, str]]]:
        """One read of every run record (#2660): the readable records, and
        (path, why) for each one present but unusable (a read error, or
        whole JSON that is not an object). An unusable record may be a live
        gate's slot whose class is unknown, so while one exists no gate is
        granted, and the reap never removes one. Both lists come from the
        same read, so a record cannot read in one and fail in the other.
        The caller holds the admission lock."""
        records: list[dict[str, object]] = []
        unusable: list[tuple[Path, str]] = []
        for path in sorted((self.root / "runs").glob("*.json")):
            data, why = read_state_json(path, settle=False)
            if data is not None:
                records.append(data)
            elif why is not None:
                unusable.append((path, why))
        return records, unusable

    def parent_is_live(self, run_id: str) -> bool:
        """Whether `run_id` names a parent run whose holder still lives: the
        runs/ ticket is present and its pid passes the same `_alive` check
        `_reap` applies before a grant. A stale file left behind, or the env
        var alone, is not a parent (#1146)."""
        data = self.entry(self.root / "runs" / f"{run_id}.json")
        return data is not None and _alive(data.get("pid"))

    def enqueue(
        self,
        cls: str,
        command: list[str],
        rerun: bool = False,
        nested_phase: bool = False,
        phase_priority_source: str | None = None,
        priority: str | None = None,
        priority_reason: str | None = None,
        cross_differentials_opt_in: bool = False,
        disk: dict[str, object] | None = None,
    ) -> tuple[str, Path]:
        run_id = f"{time.time_ns()}-{uuid.uuid4().hex[:8]}"
        ticket: dict[str, object] = {
            "id": run_id, "pid": os.getpid(), "class": cls,
            "queued_at": time.time(), "command": command, "rerun": rerun,
            "nested_phase": nested_phase, "phase_priority": phase_priority_source,
            "priority": priority, "priority_reason": priority_reason,
            "cwd": os.getcwd(),
            "cross_differentials_opt_in": cross_differentials_opt_in,
            "defer_waiting": [],
        }
        # #3485: disk fields only when a pool matched. With no pool file,
        # or no matching pool, the ticket stays byte-identical to the one
        # an older gate.py writes, field order included.
        if disk is not None:
            ticket.update(disk)
        self._locked()
        try:
            self._reap()
            path = self.root / "queue" / f"{run_id}.json"
            write_state_atomic(path, json.dumps(ticket))
        finally:
            self._unlocked()
        return run_id, path

    def note_deferred(
        self, defer_id: str, cls: str, command: list[str], blockers: list[str],
        priority: str | None, priority_reason: str | None,
    ) -> None:
        """Record (or refresh) a gate deferred before it could queue
        (#1406), so `gate.py status` from another process can show it and
        what it waits on. Reaped like a ticket when its pid dies."""

        entry: dict[str, object] = {
            "id": defer_id, "pid": os.getpid(), "class": cls,
            "queued_at": time.time(), "command": command,
            "defer_waiting": list(blockers),
            "priority": priority, "priority_reason": priority_reason,
            "cwd": os.getcwd(),
        }
        self._locked()
        try:
            path = self.root / "deferred" / f"{defer_id}.json"
            existing = self.entry(path)
            if existing is not None:
                entry["queued_at"] = existing.get("queued_at", entry["queued_at"])
                if existing.get("defer_waiting") == entry["defer_waiting"]:
                    return
            write_state_atomic(path, json.dumps(entry))
        finally:
            self._unlocked()

    def clear_deferred(self, defer_id: str) -> None:
        self._locked()
        try:
            (self.root / "deferred" / f"{defer_id}.json").unlink(missing_ok=True)
        finally:
            self._unlocked()

    def deferred(self) -> list[dict[str, object]]:
        out = []
        for path in sorted((self.root / "deferred").glob("*.json")):
            data = self.entry(path)
            if data is not None:
                out.append(data)
        return out

    def set_defer_waiting(self, run_id: str, blockers: list[str]) -> None:
        """Record what a queued gate is deferred by (#1406), so `status`
        and `queue` from another process can name it."""

        self._locked()
        try:
            path = self.root / "queue" / f"{run_id}.json"
            data = self.entry(path)
            if data is None or data.get("defer_waiting") == list(blockers):
                return
            data["defer_waiting"] = list(blockers)
            write_state_atomic(path, json.dumps(data))
        finally:
            self._unlocked()

    def _write_disk_waiting(
            self, path: Path, data: dict[str, object], blockers: list[str]) -> None:
        """The ticket's current disk blockers, written only on a change
        (#3485); the caller holds the admission lock. The in-memory
        ordering marks tickets() sets never reach the file."""
        if data.get("disk_waiting") == list(blockers):
            return
        data["disk_waiting"] = list(blockers)
        clean = {key: value for key, value in data.items()
                 if key not in ("interleave_selected", "rerun_promoted")}
        write_state_atomic(path, json.dumps(clean))

    def set_disk_waiting(self, run_id: str, blockers: list[str]) -> None:
        """Record what a queued gate's disk grant waits on (#3485), in
        the style of set_defer_waiting; the queue loop clears it when a
        different wait owns the gate, so the ticket never names a stale
        blocker."""
        self._locked()
        try:
            path = self.root / "queue" / f"{run_id}.json"
            data = self.entry(path)
            if data is None or "disk_waiting" not in data:
                return
            self._write_disk_waiting(path, data, blockers)
        finally:
            self._unlocked()

    def _reserve_disk_locked(
        self, run_id: str, cls: str,
        tickets: list[tuple[Path, dict[str, object]]], index: int,
    ) -> list[str]:
        """Reserve this ticket's disk need, or say what it waits on
        (#3485). Empty means the grant may proceed: no pool matched the
        ticket, a live parent holds the bytes, or the sidecar now stands
        in the pool ledger.

        The caller holds the admission lock, and the core takes the
        pool's flock inside it, so the two domains nest in one direction
        only and no ticket behind the head can slip between a grant
        decision and its reserve. Same-tier tickets ahead on the same
        pool keep their declared needs protected — first-fit would
        starve the large gate indefinitely, and protection also covers a
        head parked in its memory wait, which carries no disk marker at
        all — while a defer-waiting ticket blocks nobody, disk included.
        Doubt pauses by name: a pool file gone or turned malformed
        mid-queue, a declared pool that no longer matches, or a refusal
        from the core all come back as current blockers, and the ticket
        keeps its place for the next poll. A reserve the core accepts is
        committed live in the same critical section: the run is about to
        start, and a live row whose lease runs out is only ever an ask,
        where an expired reservation no journal knows is a row reconcile
        may free — not a fate a gate still running should meet."""
        _path, data = tickets[index]
        if "disk_pool_id" not in data or data.get("disk_exempt"):
            return []
        pool_id = data.get("disk_pool_id")
        need = _disk_need(data)
        operation_id = data.get("disk_operation_id")
        control_dir = data.get("disk_control_dir")
        if (not isinstance(pool_id, str) or not pool_id or need <= 0
                or not isinstance(control_dir, str) or not control_dir
                or not isinstance(operation_id, str)
                or re.fullmatch(r"[0-9a-f]{32}", operation_id) is None):
            return [f"disk-ticket-malformed: ticket {run_id} names a disk pool "
                    "but no usable pool id, control directory, positive "
                    "disk_need_bytes and 32-hex disk_operation_id together, "
                    "so the grant pauses rather than reserve a guess (#3485)"]
        if not _disk_pool_file_present():
            return [f"disk-pool-file-missing: this ticket declared pool "
                    f"{pool_id} in {_disk_pool_file_path()}, and that file is "
                    "gone now; restore it or requeue the gate where no pool "
                    "matches (#3485)"]
        try:
            module = _pool_admission()
            pool_file = _load_disk_pool_file(module)
            if pool_file is None:
                return [f"disk-pool-file-missing: this ticket declared pool "
                        f"{pool_id} in {_disk_pool_file_path()}, and that file "
                        "is gone now; restore it or requeue the gate where no "
                        "pool matches (#3485)"]
            cwd = Path(str(data.get("cwd") or os.getcwd()))
            pool = module.find_gate_pool(pool_file, cwd)
            if pool is None or str(pool.id) != pool_id:
                found = "no pool" if pool is None else f"pool {pool.id}"
                return [f"disk-pool-missing: this ticket declared pool "
                        f"{pool_id}, and {_disk_pool_file_path()} now matches "
                        f"{cwd} with {found}; a queued ticket isn't charged "
                        "to a different pool than the one it declared (#3485)"]
            if str(pool.control_dir) != control_dir:
                return [f"disk-pool-moved: pool {pool_id}'s ledger stood in "
                        f"{control_dir} when this ticket declared it "
                        f"(pool file sha256={data.get('disk_pool_file_sha256')}), "
                        f"and {_disk_pool_file_path()} now names "
                        f"{pool.control_dir} (sha256={pool.source_sha256}); "
                        "selling this ticket from the new directory would "
                        "oversell one budget across two ledgers, so the grant "
                        "pauses until the old ledger is restored or the gate "
                        "requeues (#3485)"]
            my_tier = _tier(data)
            protected = sum(
                _disk_need(other) for _other_path, other in tickets[:index]
                if _tier(other) == my_tier and not _defer_waiting(other)
                and other.get("disk_pool_id") == pool_id
                and other.get("disk_control_dir") == control_dir
                # A ticket ahead whose reserve already landed (its commit
                # or run record failed, say) stands in the ledger itself;
                # protecting its need too would count its bytes twice.
                and not other.get("disk_reservation_id"))
            owner = module.owner_record(
                kind="gate", identity=run_id, registry=str(self.root),
                run_id=run_id)
            sidecar = module.reserve(
                pool, name=f"gate-{run_id}", nbytes=need, kind="gate",
                owner=owner, purpose=f"gate {cls} run {run_id}",
                operation_id=operation_id,
                protected_bytes=protected,
                lock_timeout=DISK_POOL_LOCK_TIMEOUT_S)
            # The grant state stands from the moment the sidecar does:
            # a commit or run record that fails from here leaves a row
            # this process still knows how to release, and the ticket
            # names it so later tickets don't protect it a second time.
            self._disk_grants[run_id] = (pool, str(sidecar.reservation_id))
            data["disk_reservation_id"] = str(sidecar.reservation_id)
            # Same operation on a retry, so a commit that failed last poll
            # resumes the row the reserve already bought.
            module.commit(pool, str(sidecar.reservation_id), proof="gate-run",
                          lock_timeout=DISK_POOL_LOCK_TIMEOUT_S)
        except Exception as exc:
            return [str(exc) or exc.__class__.__name__]
        return []

    def release_disk(self, run_id: str) -> str | None:
        """Return a finished run's disk reservation (#3485), or the
        failure's text. The caller records a failure and never lets it
        change the gate's exit code; the bytes stay counted in the pool
        ledger until reconcile, which is the safe direction. A failed
        release keeps the grant state, so a later cleanup can try the
        same row again instead of forgetting it."""
        held = self._disk_grants.get(run_id)
        if held is None:
            return None
        pool, reservation_id = held
        try:
            _pool_admission().release(pool, reservation_id, proof="run-finished",
                                      lock_timeout=DISK_POOL_LOCK_TIMEOUT_S)
        except Exception as exc:
            return str(exc) or exc.__class__.__name__
        self._disk_grants.pop(run_id, None)
        return None

    def grant_blockers(
        self,
        run_id: str,
        cls: str,
        tickets: list[tuple[Path, dict[str, object]]],
        runs: list[dict[str, object]],
        unusable: list[tuple[Path, str]] | None = None,
    ) -> list[tuple[str, dict[str, object], str]]:
        """What blocks `run_id` from a grant: (kind, ticket-or-run, reason)
        rows implementing exactly the class rules `try_grant` applies, so
        `queue --explain` can name the same blockers a grant would see.
        Disk isn't judged here (#3485): only a ticket these rules admit
        reaches the pool, and its ticket then carries the current disk
        blockers for the same readers."""
        ids = [str(data["id"]) for _, data in tickets]
        if run_id not in ids:
            return []
        index = ids.index(run_id)
        # #2064: a defer-waiting ticket holds no slot and blocks nobody.
        # It is not admissible (its own gate is parked in its defer
        # poll), so an admissible ticket behind it must not wait idle
        # behind it; when its deferral clears it takes its place in
        # grant order again. Its defer_waiting field is written by its
        # own gate process (set_defer_waiting), so this reads live.
        ahead = [ticket for ticket in tickets[:index] if not _defer_waiting(ticket[1])]
        # #2660: an unusable run record blocks every class; its class and
        # owner cannot be read, so it counts as a running exclusive gate.
        unreadable: list[tuple[str, dict[str, object], str]] = [
            ("run", {"id": path.stem, "path": str(path), "unusable": why}, "unusable")
            for path, why in (unusable or [])
        ]
        if cls == "exclusive":
            return (
                unreadable
                + [("ticket", data, "ahead") for _, data in ahead]
                + [("run", run, "running") for run in runs]
            )
        # Shared (#1180): a ticket of a higher tier ahead blocks, as does
        # an exclusive ticket of this waiter's tier or above — an owner
        # ticket sorts ahead of every ordinary exclusive ticket, so only
        # a same-tier exclusive can stand ahead of it. Otherwise the
        # waiter takes a slot only behind the shared tickets ahead of it
        # in grant order: runs plus shared-ahead must leave a slot free.
        # Before this, shared waiters never blocked each other, so when a
        # barrier lifted the freed slots went to whichever 1s poll fired
        # first (2026-11-09 8:54 PM ET: a ticket queued at 8:49 PM started
        # while tickets queued at 6:15 PM still waited) — a fairness bug
        # against the FIFO this order claims, with unbounded starvation.
        my_tier = _tier(tickets[index][1])
        blockers: list[tuple[str, dict[str, object], str]] = [
            ("ticket", data, "ahead")
            for _, data in ahead
            if _tier(data) < my_tier
            or (data.get("class") == "exclusive" and _tier(data) <= my_tier)
        ]
        blockers += [("run", run, "running") for run in runs if run.get("class") == "exclusive"]
        if not blockers:
            if tickets[index][1].get("rerun_promoted"):
                # #2085: an aged rerun takes a slot that is actually
                # free; the ordinary tickets ahead of it do not consume
                # the slot against it. Owner-tier and exclusive
                # blockers above still apply, and running gates are
                # never preempted.
                if len(runs) >= self.effective_slots():
                    blockers += [("run", run, "slots-full") for run in runs]
            else:
                ahead_shared = [data for _, data in ahead if data.get("class") != "exclusive"]
                if len(runs) + len(ahead_shared) >= self.effective_slots():
                    if ahead_shared:
                        blockers += [("ticket", data, "ahead") for data in ahead_shared]
                    else:
                        blockers += [("run", run, "slots-full") for run in runs]
        return unreadable + blockers

    def try_grant(self, run_id: str, cls: str) -> bool:
        """Grant admission if FIFO order, the class rules and the disk
        pool allow it (#3485). The class rules decide first, and only a
        ticket they admit reaches the pool: the reserve runs here, inside
        the admission lock, so the order this snapshot just proved is the
        order the bytes are sold in."""
        self._last_disk_waiting = []
        self._locked()
        try:
            self._reap()
            tickets = self.tickets()
            ids = [str(data["id"]) for _, data in tickets]
            if run_id not in ids:
                return False
            index = ids.index(run_id)
            my_path, my_data = tickets[index]
            # #2660: one snapshot of the run records decides the grant: no
            # grant at all while one cannot be read, and the class rules
            # see exactly the records that read (the same rows lead
            # grant_blockers' answer for `queue --explain`).
            runs, unusable = self.run_records()
            for path, why in unusable:
                _state_note(path, why, f"{UNUSABLE_RUN_EFFECT} ({UNUSABLE_RUN_CLEAR}):",
                            issue="#2660")
            if unusable or self.grant_blockers(run_id, cls, tickets, runs):
                # Not a disk wait: an unreadable run or the class rules own
                # this ticket now, so its disk blockers aren't current.
                if "disk_waiting" in my_data:
                    self._write_disk_waiting(my_path, my_data, [])
                return False
            disk_blockers = self._reserve_disk_locked(run_id, cls, tickets, index)
            if disk_blockers:
                self._last_disk_waiting = list(disk_blockers)
                try:
                    self._write_disk_waiting(my_path, my_data, disk_blockers)
                except OSError:
                    # The loop still knows, and the next poll writes it
                    # again; a full admission directory shouldn't kill a
                    # ticket whose row this process is holding.
                    pass
                return False
            if "disk_waiting" in my_data:
                my_data["disk_waiting"] = []
            my_data["started_at"] = time.time()
            my_data.pop("interleave_selected", None)
            try:
                write_state_atomic(self.root / "runs" / my_path.name, json.dumps(my_data))
                my_path.unlink()
            except Exception as exc:
                if run_id not in self._disk_grants:
                    raise
                # The sidecar landed and the run record didn't (ENOSPC
                # reads this way). Give the bytes back, take any half
                # record away, and keep the ticket for the next poll
                # rather than strand a live row no run will release.
                release_error = self.release_disk(run_id)
                try:
                    (self.root / "runs" / my_path.name).unlink(missing_ok=True)
                except OSError:
                    pass
                if release_error is None:
                    my_data["disk_reservation_id"] = None
                    fate = "the reservation was released"
                else:
                    fate = (f"the reservation couldn't be released either "
                            f"({release_error}), so its bytes stay counted")
                blocker = (f"disk-grant-record-failed: the run record for "
                           f"{run_id} couldn't be written ({exc}); {fate}, and "
                           "the ticket keeps its place (#3485)")
                self._last_disk_waiting = [blocker]
                self._write_disk_waiting(my_path, my_data, [blocker])
                return False
            return True
        finally:
            self._unlocked()

    def position(self, run_id: str) -> tuple[int, int]:
        self._locked()
        try:
            self._reap()
            tickets = self.tickets()
            ids = [str(data["id"]) for _, data in tickets]
            pos = ids.index(run_id) + 1 if run_id in ids else 0
            return pos, len(self.runs())
        finally:
            self._unlocked()

    def finish(self, run_id: str) -> None:
        self._locked()
        try:
            (self.root / "runs" / f"{run_id}.json").unlink(missing_ok=True)
        finally:
            self._unlocked()

    def record(self, event: dict[str, object]) -> None:
        with (self.root / "history.jsonl").open("a") as fh:
            fh.write(json.dumps(event, sort_keys=True) + "\n")

    def history(self) -> list[dict[str, object]]:
        path = self.root / "history.jsonl"
        if not path.exists():
            return []
        out: list[dict[str, object]] = []
        for line in path.read_text(errors="replace").splitlines():
            try:
                row = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(row, dict):
                out.append(row)
        return out


def _refuse_blackout(window: BlackoutWindow, instant: dt.datetime) -> int:
    nxt = window.next_start_after(instant).astimezone(window.tz)
    print(
        f"gate: blackout {window.describe()}: no gate may start now; "
        f"next allowed start {nxt:%Y-%m-%d %H:%M %Z}; "
        "rerun then, or pass --ignore-blackout to override (recorded)",
        flush=True,
    )
    return BLACKOUT_EXIT


def _selected_steps(command: list[str]) -> list[str]:
    selected: list[str] = []
    for index, word in enumerate(command):
        if word == "--selected" and index + 1 < len(command):
            selected.extend(command[index + 1].split(","))
        elif word.startswith("--selected="):
            selected.extend(word.split("=", 1)[1].split(","))
    return [step for step in selected if step]


def _command_base(command: list[str]) -> str | None:
    """The command's --base, parsed once for the whole run, or None.

    The spellings validate.py's argparse accepts for a named option:
    `--base REF` and `--base=REF`, with the last one winning when a caller
    repeats it. Three readers used to scan for the first bare `--base`
    themselves, so `--base=REF` selected the default touched set, recorded
    no base in the ledger, and a trailing `--base` made the ledger writer
    raise and drop the row in silence. A base with no value raises
    ValueError here instead, before anything runs.
    """

    base: str | None = None
    index = 0
    while index < len(command):
        word = command[index]
        if word == "--base":
            if index + 1 >= len(command) or command[index + 1].startswith("--"):
                raise ValueError("--base needs a ref, as --base REF or --base=REF")
            base = command[index + 1]
            index += 2
            continue
        if word.startswith("--base="):
            base = word.split("=", 1)[1]
        index += 1
    if base is not None and not base:
        raise ValueError("--base needs a ref, as --base REF or --base=REF")
    return base


def _priority_request(
    args: argparse.Namespace,
) -> tuple[str | None, str | None, str | None]:
    """This caller's owner-priority request (#1180): (priority, reason,
    problem). --priority wins over $GATE_PRIORITY and --priority-reason
    over $GATE_PRIORITY_REASON. Unset/empty/`normal` means no priority.
    `owner` requires a non-empty reason (an issue number, an owner
    quote): the reason is recorded in the ticket, history and ledger
    and printed by `status` and `queue`, so a fast-tracked gate can
    always be traced to who asked. Any other value is refused rather
    than silently run as ordinary."""

    raw = getattr(args, "priority", None)
    source = "--priority"
    if raw is None:
        raw = os.environ.get("GATE_PRIORITY")
        source = "$GATE_PRIORITY"
    value = (raw or "").strip().lower()
    if value in ("", "normal"):
        return None, None, None
    if value != "owner":
        return None, None, (
            f"{source}={raw!r} is not a priority this gate knows "
            "(use `owner` with a reason, or leave it unset for normal)"
        )
    reason_raw = getattr(args, "priority_reason", None)
    if reason_raw is None:
        reason_raw = os.environ.get("GATE_PRIORITY_REASON")
    reason = (reason_raw or "").strip()
    if not reason:
        return None, None, (
            "owner priority needs a reason: pass --priority-reason \"#1234 owner fast-track\" "
            "or set $GATE_PRIORITY_REASON; it is recorded in the ticket and ledger"
        )
    return "owner", reason, None


#: DAG label declaring a step timing-sensitive: only such a step needs the
#: whole host, so only a rerun naming one takes the exclusive class (#1260
#: rerun-shared-class).
TIMING_SENSITIVE_LABEL = "gate-exclusive"


def _dag_step_labels() -> dict[str, set[str]]:
    """Every flattened DAG step's labels, or {} when the graph cannot load.

    An empty map makes every selected step unknown, and unknown steps fail
    closed to exclusive in `_timing_sensitive_steps`."""
    root = Path(__file__).resolve().parent.parent
    try:
        done = subprocess.run(
            [str(root / "common" / "bin" / "dagrun"), "json", "--dag",
             str(root / "validation.dag.yaml")],
            capture_output=True, text=True, timeout=120, check=False,
        )
        raw = json.loads(done.stdout)
        steps: dict[str, set[str]] = {}
        for value in raw.get("steps", []):
            if not isinstance(value, dict):
                continue
            group, job = value.get("group"), value.get("job")
            labels = value.get("labels")
            if isinstance(group, str) and isinstance(job, str):
                steps[f"{group}.{job}"] = (
                    {label for label in labels if isinstance(label, str)}
                    if isinstance(labels, list) else set()
                )
        return steps
    except Exception:
        return {}


def _timing_sensitive_steps(
    selected: list[str],
    labels_by_tag: dict[str, set[str]] | None = None,
) -> list[str]:
    """Selected steps that need the exclusive class (#1260).

    A step is timing-sensitive only when the DAG declares it with
    ``TIMING_SENSITIVE_LABEL``; a step the DAG does not name is unknown and
    fails closed, because the gate cannot prove it is not timing-sensitive."""
    if labels_by_tag is None:
        labels_by_tag = _dag_step_labels()
    return [
        step for step in selected
        if step not in labels_by_tag
        or TIMING_SENSITIVE_LABEL in labels_by_tag[step]
    ]
#: How fresh a local validate pass must be for a full gate (#1262).
LOCAL_PREFLIGHT_MAX_AGE_S = 24 * 3600
#: Directory of local-pass records written by validate.py (#1262). Shared
#: with validate.py; either env name overrides it (gate tests use GATE_*).
LOCAL_PREFLIGHT_DIR_ENVS = ("AGENT_UTILS_LOCAL_PREFLIGHT_DIR", "GATE_LOCAL_PREFLIGHT_DIR")


def _local_preflight_dir() -> Path:
    for name in LOCAL_PREFLIGHT_DIR_ENVS:
        if os.environ.get(name):
            return Path(os.environ[name])
    return Path("~/.local/state/agent-utils/local-validate-passes").expanduser()


def _working_tree_hash(root: Path) -> str | None:
    """Hash of the working tree (staged, unstaged, untracked), or None.

    Identical computation to validate.py's: a throwaway index, so the real
    index is never touched."""
    try:
        import tempfile
        with tempfile.TemporaryDirectory(prefix="gate-tree-", dir=_gate_tmp_root()) as tmp:
            env = {**os.environ, "GIT_INDEX_FILE": str(Path(tmp) / "index")}
            def git(*argv: str) -> str:
                done = subprocess.run(["git", "-C", str(root), *argv],
                                      capture_output=True, text=True, env=env, check=False)
                if done.returncode != 0:
                    raise OSError(done.stderr.strip())
                return done.stdout.strip()
            git("read-tree", "HEAD")
            git("add", "-A")
            return git("write-tree")
    except Exception:
        return None


def _tree_identity(root: Path) -> tuple[str | None, str | None]:
    """(HEAD, working-tree hash) of the checkout at `root`, None for either
    git cannot give (#2311)."""

    try:
        done = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"],
                              capture_output=True, text=True, check=False)
        head = done.stdout.strip() if done.returncode == 0 and done.stdout.strip() else None
    except OSError:
        head = None
    return head, _working_tree_hash(root)


def midrun_change(start: tuple[str | None, str | None],
                  end: tuple[str | None, str | None]) -> str | None:
    """Why the checkout a run started on is not the one it ended on, or None
    (#2311). A side git could not read is unknown, never a change."""

    reasons = []
    if start[0] and end[0] and start[0] != end[0]:
        reasons.append(f"HEAD moved {start[0][:12]} -> {end[0][:12]}")
    if start[1] and end[1] and start[1] != end[1]:
        reasons.append(f"working tree changed {start[1][:12]} -> {end[1][:12]}")
    return "; ".join(reasons) or None


def _identity_at_start(
        root: Path, base_ref: str | None,
) -> tuple[tuple[str | None, str | None], str | None, str | None]:
    """(tree identity, base ref SHA, merge-base SHA) for a run whose
    command named `base_ref`, in `root`, read before the run can move
    anything (#3142). The caller parsed the base once for the whole run.

    Only an explicit `--base` gives the two base SHAs, on the same terms an
    admitted run has always recorded them: a default base gate.py guessed
    here wouldn't be the one the command selected against. A field git
    can't give is None, never an error, because identity is evidence beside
    the verdict and it mustn't change the verdict."""
    identity = _tree_identity(root)
    base_sha = _git_rev_parse(base_ref, root, commit=True) if base_ref else None
    merge_base = None
    if identity[0] and base_sha:
        try:
            done = subprocess.run(
                ["git", "merge-base", identity[0], base_sha], cwd=root,
                capture_output=True, text=True, timeout=10)
            merge_base = done.stdout.strip() if done.returncode == 0 else None
        except Exception:
            merge_base = None
    return identity, base_sha, merge_base


def _is_full_gate(command: list[str]) -> bool:
    """Whether `command` is a full validation gate (#1262): a validate.py
    run that is not a step-selected, list-only, JSON-plan, or self-test
    invocation. `--json` implies `--list` in validate.py (#3242)."""
    joined = " ".join(command)
    return (
        any(word.endswith("validate.py") for word in command)
        and "--selected" not in joined
        and "--list" not in command
        and "--json" not in command
        and "--self-test" not in command
    )


def _fresh_local_pass(root: Path, now: float | None = None) -> bool:
    """Whether a local validate pass for this exact tree is fresh (#1262)."""
    tree = _working_tree_hash(root)
    if tree is None:
        return False
    try:
        record = json.loads((_local_preflight_dir() / f"{tree}.json").read_text())
        import calendar
        finished = calendar.timegm(time.strptime(record["finished_utc"], "%Y-%m-%dT%H:%M:%SZ"))
        return (now or time.time()) - finished <= LOCAL_PREFLIGHT_MAX_AGE_S
    except Exception:
        return False


def _rerun_problem(command: list[str]) -> str | None:
    """Why `command` is not a short rerun of named steps, or None if it is."""

    selected = _selected_steps(command)
    if not selected:
        return "a rerun names its steps with --selected A,B"
    if len(selected) > RERUN_MAX_STEPS:
        return f"{len(selected)} steps selected; a rerun takes at most {RERUN_MAX_STEPS}"
    return None


def _repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def _validate_script_index(command: list[str]) -> int | None:
    """Where this checkout's validate.py sits in `command`, or None.

    Recognition is by resolved script identity, in the position a launch
    puts it: a fake script of the same name gets neither an evidence
    directory nor the plan-only pass-through."""
    script = (_repo_root() / "scripts" / "validate.py").resolve()
    index = 1 if command and Path(command[0]).name.startswith("python") else 0
    if index:
        # CPython's own options can sit before the script, so
        # `python -W ignore scripts/validate.py` is still validate. -W and
        # -X take an argument and can end a cluster, attached or separate.
        # -c and -m stop the scan, because what follows isn't a script.
        # This prevents accidents rather than enforcing a boundary: an
        # arbitrary command still gates, and `env python3 ...` isn't here.
        while index < len(command):
            word = command[index]
            if word == "--":
                index += 1; break
            if word == "--check-hash-based-pycs":
                index += 2; continue
            cluster = re.fullmatch(r"-[bBdEiILOPqsSRtuvx]*([WX].*)?", word)
            if not cluster or word == "-":
                break
            index += 2 if cluster.group(1) in ("W", "X") else 1
    if index >= len(command):
        return None
    try:
        named = (Path.cwd() / command[index]).resolve()
    except OSError:
        return None
    return index if named == script else None


def _is_json_plan(command: list[str]) -> bool:
    """Whether `command` is this checkout's `validate.py --json` (#3242)."""
    index = _validate_script_index(command)
    return index is not None and "--json" in command[index + 1:]


def _validate_change(command: list[str]) -> tuple[str, str] | None:
    """The `commit REV` or `range A..B` this checkout's validate.py was
    asked for, in the one position its own parser accepts a verb."""
    index = _validate_script_index(command)
    if index is None:
        return None
    args = command[index + 1:]
    if len(args) >= 2 and args[0] in ("commit", "range") and not args[1].startswith("-"):
        return args[0], args[1]
    return None


def _git_line(root: Path, *argv: str) -> str | None:
    try:
        done = subprocess.run(["git", *argv], cwd=root, capture_output=True,
                              text=True, timeout=10)
    except Exception:
        return None
    line = done.stdout.strip()
    return line if done.returncode == 0 and line else None


def _change_base(command: list[str], root: Path) -> tuple[str, str | None] | None:
    """(effective base, its SHA) for a commit or range, or None (#3242).

    This mirrors validate.py's own `change_range`: a commit is judged
    against its first parent, a root commit names itself (that's the base
    its plan carries), `A..B` starts at A and `A...B` at the merge base.
    A change git can't resolve keeps its own name with no SHA, because
    falling back to the default base would record a run nobody asked for.
    """
    change = _validate_change(command)
    if change is None:
        return None
    verb, value = change
    label = f"{verb} {value}"
    if verb == "commit":
        target = _git_rev_parse(value, root, commit=True)
        if target is None:
            return label, None
        listed = _git_line(root, "rev-list", "--parents", "-n", "1", target)
        if listed is None:
            return label, None
        parents = listed.split()[1:]
        sha = parents[0] if parents else target
        return sha, sha
    for spelling, from_merge_base in (("...", True), ("..", False)):
        if spelling in value:
            left, _, right = value.partition(spelling)
            break
    else:
        return label, None
    if not left or not right or ".." in right:
        return label, None
    before = _git_rev_parse(left, root, commit=True)
    target = _git_rev_parse(right, root, commit=True)
    if before is None or target is None:
        return label, None
    if from_merge_base:
        merged = _git_line(root, "merge-base", before, target)
        if merged is None:
            return label, None
        before = merged
    return before, before


def _effective_base(
        command: list[str], base_ref: str | None, root: Path,
) -> tuple[str, str | None]:
    """The base validate.py will select against, beside its SHA."""
    if base_ref:
        return base_ref, _git_rev_parse(base_ref, root, commit=True)
    change = _change_base(command, root)
    if change is not None:
        return change
    return "origin/main", _git_rev_parse("origin/main", root, commit=True)


def preflight_changed_paths(root: Path, base: str) -> list[str] | None:
    """Paths of `root` that differ from `base`: committed since the merge base,
    uncommitted and untracked, the set `validate.py --base` selects from.
    None when git cannot say (no such base, no merge base, not a checkout)."""

    def git(*argv: str) -> str | None:
        try:
            done = subprocess.run(["git", *argv], cwd=root, capture_output=True, text=True,
                                  check=False)
        except OSError:
            return None
        return done.stdout if done.returncode == 0 else None

    merge_base = git("merge-base", base, "HEAD")
    if merge_base is None or not merge_base.strip():
        return None
    out: set[str] = set()
    for argv in (("diff", "--no-renames", "--name-only", f"{merge_base.strip()}...HEAD"),
                 ("diff", "--no-renames", "--name-only", "HEAD"),
                 ("ls-files", "--others", "--exclude-standard")):
        listed = git(*argv)
        if listed is None:
            return None
        out.update(line for line in listed.splitlines() if line)
    return sorted(out)


def _rustfmt_input(path: str) -> bool:
    name = path.rsplit("/", 1)[-1]
    return path.endswith(".rs") or name in ("Cargo.toml", *PREFLIGHT_ROOT_RUSTFMT)


def preflight_touched_steps(paths: list[str] | None) -> list[str]:
    """The conditional preflight steps (#2308) that `paths` call for; every one
    of them when the touched set is unknown (None)."""

    if paths is None:
        return [PREFLIGHT_ISSUE_STEP, *PREFLIGHT_FMT_STEPS.values()]
    steps: list[str] = []
    if any(path.startswith(".minibeads/") for path in paths):
        steps.append(PREFLIGHT_ISSUE_STEP)
    root_config = any(path in PREFLIGHT_ROOT_RUSTFMT for path in paths)
    for directory, step in PREFLIGHT_FMT_STEPS.items():
        if root_config or any(path.startswith(f"{directory}/") and _rustfmt_input(path)
                              for path in paths):
            steps.append(step)
    return steps


def preflight_selection(base_ref: str | None,
                        root: Path | None = None) -> tuple[list[str], str | None]:
    """(the preflight's steps, a note to print or None) for a gate whose
    command named `base_ref`: PREFLIGHT_STEPS plus the conditional steps
    for this checkout's change against it. PREFLIGHT_DEFAULT_BASE stands
    in when the command named none, for step selection only; the name
    checkers make their own comparable choice."""

    base = base_ref or PREFLIGHT_DEFAULT_BASE
    paths = preflight_changed_paths(root or _repo_root(), base)
    note = None
    if paths is None:
        note = (f"gate: the change against {base} is unknown (no merge base), so the "
                "preflight runs the issue-parse and every rustfmt check too (#2308)")
    return [*PREFLIGHT_STEPS, *preflight_touched_steps(paths)], note


def preflight_command(steps: list[str] | tuple[str, ...] = PREFLIGHT_STEPS) -> list[str]:
    """The preflight's command: `steps` through the validation graph, or
    $GATE_PREFLIGHT_COMMAND run by the shell."""

    override = os.environ.get("GATE_PREFLIGHT_COMMAND")
    if override:
        return ["/bin/sh", "-c", override]
    root = _repo_root()
    return [str(root / "common" / "bin" / "dagrun"), "run",
            "--dag", str(root / "validation.dag.yaml"), "--keep-going", "--no-profile",
            "--selected", ",".join(steps)]


def run_preflight(slice_name: str | None = None,
                  steps: list[str] | tuple[str, ...] = PREFLIGHT_STEPS,
                  base_ref: str | None = None,
                  ) -> tuple[bool, float, list[str], list[str]]:
    """Run the preflight in this checkout: (passed, seconds, failed steps, lines to show).

    Contained like a gate (#1370): the per-gate CPU cap and nice 10 through
    `_contained_command`, with the scheduler widths capped the same way.
    The command's base reaches the checks as $VALIDATE_BASE, exactly as
    validate.py hands it to its own children, and no base clears an
    ambient value rather than letting it pose as the lane's choice."""

    started = time.time()
    quota_cpus = host_cpu_quota_cpus()
    run_id = f"preflight-{os.getpid()}"
    command, contained = _contained_command(preflight_command(steps), run_id, quota_cpus, slice_name)
    if contained:
        print(f"gate: preflight containment: systemd scope agent-utils-gate-{run_id}, "
              f"CPUQuota={quota_cpus * 100}% ({quota_cpus} CPUs), "
              f"nice {CONTAINMENT_NICE} (#1370)", flush=True)
    environment = _child_environment(**_capped_environment(quota_cpus))
    if base_ref is None:
        environment.pop("VALIDATE_BASE", None)
    else:
        environment["VALIDATE_BASE"] = base_ref
    try:
        proc = subprocess.run(command, cwd=_repo_root(), env=environment,
                              stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, errors="replace")
        returncode, lines = proc.returncode, proc.stdout.splitlines()
    except OSError as exc:
        returncode, lines = 127, [f"gate: preflight could not start: {exc}"]
    seconds = time.time() - started
    if returncode == 0:
        return True, seconds, [], []
    failed = sorted({m.group(1) for line in lines if (m := _FAILED_STEP.search(line))})
    shown = [line for line in lines
             if any(line.startswith(f"[{step}]") for step in failed) and "elapsed, no test" not in line]
    return False, seconds, failed, shown or lines[-40:]


def _slot_root_module() -> ModuleType:
    import importlib.util
    path = Path(__file__).with_name("slot_root.py")
    spec = importlib.util.spec_from_file_location("agent_utils_slot_root", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _checkout_head(root: Path) -> str:
    return str(_slot_root_module().checkout_head(root))


def _slot_root_problem(root: Path, *, allow: bool = False) -> str | None:
    problem = _slot_root_module().slot_root_problem(root, allow=allow)
    return None if problem is None else str(problem)


def run_admitted(args: argparse.Namespace, command: list[str]) -> int:
    index = _validate_script_index(command)
    if index is not None and any(
            word == "--steps" or word.startswith("--steps=")
            or word == "--groups" or word.startswith("--groups=")
            for word in command[index + 1:]):
        # Sharding modes aren't landing evidence, and land-main reads
        # the newest passing gate row without checking selection.
        print("gate: --steps and --groups shard CI; they don't gate", file=sys.stderr)
        return 2
    if _is_json_plan(command):
        # A plan measures no tree and runs no step, so admission, the
        # preflight and the local-pass requirement would only delay it,
        # and gate's own chatter would pollute the JSON on stdout (#3242).
        return subprocess.run(command, check=False).returncode
    try:
        base_ref = _command_base(command)
    except ValueError as exc:
        print(f"gate: {exc}", flush=True)
        return 2
    spool_facts = _validate_facts(command, base_ref)
    try:
        windows = load_blackout_windows(getattr(args, "blackout_config", None))
        now = blackout_now()
    except BlackoutConfigError as exc:
        print(f"gate: {exc}", flush=True)
        return 2
    ignore = bool(getattr(args, "ignore_blackout", False))
    parent_run = os.environ.get("GATE_ADMISSION_RUN_ID")
    # A genuine nested gate (validate.py's exclusive phase) names a parent
    # run that holds a ticket in this same admission directory; the variable
    # alone also leaks into unrelated children of a running gate (tests,
    # shells), and those are fresh starts the blackout still refuses.
    nested = bool(parent_run) and (state_dir() / "runs" / f"{parent_run}.json").is_file()
    if (
        not nested
        and _is_full_gate(command)
        and any(Path(word).resolve() == _repo_root() / "scripts/validate.py" for word in command)
    ):
        root = _repo_root()
        if getattr(args, "allow_slot_root", False):
            os.environ["AGENT_UTILS_ALLOW_SLOT_ROOT"] = "1"
        print(f"gate: checkout {root} at {_checkout_head(root)}", flush=True)
        problem = _slot_root_problem(root, allow=getattr(args, "allow_slot_root", False))
        if problem:
            print(f"gate: refusing a slot root: {problem}", flush=True)
            return 2
    # #1370: the hold comes before everything a new gate would run, the
    # preflight included; a nested phase belongs to a gate already running
    # when the hold was set, and running gates are never touched.
    if not nested:
        try:
            hold_rc = _wait_for_hold(args)
        except HoldError as exc:
            print(f"gate: {exc}", flush=True)
            return 2
        if hold_rc is not None:
            return hold_rc
    active = active_blackout(windows, now)
    if active is not None and not ignore and not nested and getattr(args, "no_wait_blackout", False):
        return _refuse_blackout(active, now)
    priority, priority_reason, priority_problem = _priority_request(args)
    if priority_problem:
        print(f"gate: {priority_problem}", flush=True)
        return 2
    try:
        defer = defer_settings()
        defer_now()
    except DeferConfigError as exc:
        print(f"gate: {exc}", flush=True)
        return 2
    # #2064: the settings are re-read on every defer poll and at
    # admission (the queue loop), not only here: an operator dropping
    # or adding a signal reaches gates already queued. A file that
    # turns malformed mid-wait keeps the last good settings, logged.
    defer_stale_problem: str | None = None

    def fresh_defer() -> DeferSettings:
        nonlocal defer, defer_stale_problem
        defer, problem = reload_defer_settings(defer)
        if problem is not None and problem != defer_stale_problem:
            print(f"gate: warning: defer config reload failed ({problem}); "
                  "keeping the last good defer settings (#2064)", flush=True)
        elif problem is None and defer_stale_problem is not None:
            print("gate: defer config reloaded after the malformed file was fixed; "
                  "using the fresh settings (#2064)", flush=True)
        defer_stale_problem = problem
        return defer
    # #2062: resolve the floor verdict inputs now (fail closed on a
    # malformed file or meminfo); the waits themselves sit before the
    # preflight and before the grant, like deferral.
    mem_cls = memory_class(args, command, bool(getattr(args, "rerun", False)))
    try:
        mem_need, mem_need_source = memory_need_gib(args, mem_cls)
        try:
            mem_poll = _memory_floor().load_config().poll_s
        except Exception:
            mem_poll = 5.0  # sibling reader absent; memory_verdict admits
        memory_verdict(mem_cls, mem_need)
    except Exception as exc:
        print(f"gate: memory floor unusable: {exc}; refusing the start (#2062)", flush=True)
        return 2
    memory_wait_s = 0.0
    memory_ever = False
    rerun = bool(getattr(args, "rerun", False))
    if rerun:
        problem = _rerun_problem(command)
        if problem:
            print(f"gate: --rerun refused: {problem}", flush=True)
            return 2
        # #1260: only a timing-sensitive selection needs the whole host.
        sensitive = _timing_sensitive_steps(_selected_steps(command))
        if sensitive:
            args.cls = "exclusive"
            print(f"gate: rerun names timing-sensitive step(s) "
                  f"{', '.join(sensitive)}; runs exclusive", flush=True)
        else:
            args.cls = "shared"
            print("gate: rerun names no timing-sensitive step; "
                  "runs in the shared class (#1260 rerun-shared-class)", flush=True)
    _sweep_host_temp_roots()
    adm = Admission(state_dir(), args.slots)
    # #1146: the rerun ordering mark needs a live parent, checked with the
    # same liveness as a grant, before the parent slot is released below. An
    # explicit --rerun is never a phase, however it was invoked. The mark is
    # only the ticket's ordering field; `rerun` above stays the caller's own
    # flag for the step check, the preflight wording and blackout handling.
    nested_live = bool(parent_run and adm.parent_is_live(parent_run))
    nested_phase = nested_live and args.cls == "exclusive" and not rerun
    phase_enabled, phase_source = phase_priority() if nested_phase else (False, None)
    phase_marked = nested_phase and phase_enabled
    phase_mark_source = phase_source if phase_marked else None
    if phase_marked:
        print(f"gate: nested exclusive phase queues in the rerun tier ({phase_source})", flush=True)
    elif phase_source is not None and phase_source.endswith("; off"):
        print(f"gate: warning: phase priority off: {phase_source}", flush=True)
    # #1180: an owner gate's own nested exclusive phase is part of the
    # fast-tracked run. Children never inherit $GATE_PRIORITY (stripped in
    # _child_environment), so re-derive the tier from the live parent's
    # ticket, with the same liveness check as the phase mark. An explicit
    # --rerun or an explicit priority of its own is never overridden.
    if priority is None and nested_phase and parent_run:
        parent = adm.entry(state_dir() / "runs" / f"{parent_run}.json")
        if parent is not None and _is_owner_ticket(parent):
            inherited_reason = parent.get("priority_reason")
            priority = "owner"
            priority_reason = inherited_reason if isinstance(inherited_reason, str) else None
            print(f"gate: nested exclusive phase inherits owner priority "
                  f"from its parent gate ({priority_reason})", flush=True)
    if priority == "owner":
        print(f"gate: owner priority ({priority_reason}): this ticket sorts ahead of every "
              "queued ticket; running gates are not preempted", flush=True)
    cross_opt_in = os.environ.get(CROSS_DIFFERENTIALS_OPT_IN_ENV) == "1"
    if nested_phase and not cross_opt_in:
        selected = _selected_steps(command)
        if selected and all(step in DISABLED_CROSS_DIFFERENTIAL_STEPS for step in selected):
            print(
                "gate: nested exclusive phase names only cross differentials "
                "disabled by default (owner reply 346, 2026-11-10; #1249 "
                "cross-differentials-robust); not queued or run — rerun "
                "validate with --cross-differentials to run them on demand",
                flush=True,
            )
            return 0
    # #3485: judge the disk declaration early, with the class settled (a
    # rerun may have moved it) and the live parent still readable, but
    # before the parent's slot is released below and before anything
    # expensive runs: a malformed pool file or a need no empty pool could
    # satisfy refuses this start by name while there's still no ticket
    # and no half-freed parent. This isn't the ticket's answer, though.
    # Deferral and the preflight can take a long while, and a pool that
    # appears meanwhile — an operator's rollout, say — has to judge the
    # gate, so run_admitted resolves the declaration again immediately
    # before the enqueue below.
    live_parent = (adm.entry(state_dir() / "runs" / f"{parent_run}.json")
                   if nested_live and parent_run else None)
    disk, disk_problem = _disk_declaration(
        args.cls, getattr(args, "disk_need_bytes", None), live_parent,
        announce=False)
    if disk_problem:
        print(f"gate: {disk_problem}; refusing the start (#3485)", flush=True)
        return 2
    disk_ever: list[str] = []
    disk_wait_s = 0.0
    # A gate invoked from inside an admitted gate (validate.py running its
    # gate-exclusive steps) must not queue behind its own parent: the parent
    # process is blocked waiting for this call and will never finish. Release
    # the parent's slot first; this call then queues as a fresh top-level
    # ticket, so an exclusive phase still waits for every other gate and
    # blocks new ones, with no deadlock.
    if parent_run:
        adm.finish(parent_run)
    # #1406: defer before anything expensive runs. The gate waits here,
    # recorded under deferred/ so `status` can show it, until no protected
    # unit, measurement hold or quiet-command blocker is in force. There is
    # no deadline: deferral can never fail a gate (owner rule 346), and the
    # queue loop below re-checks before the grant, so a signal that starts
    # during the preflight still defers the start. Running gates — this
    # gate's parent included — are never paused.
    defer_id = f"defer-{time.time_ns()}-{uuid.uuid4().hex[:8]}"
    defer_ever: list[str] = []
    defer_wait_s = 0.0
    defer_poll = defer_poll_s()
    # #1489 observe mode: never wait — check once here (and once before
    # the grant below), record each would-have-deferred check in the
    # observe log, and proceed. Enforce mode waits as before.
    if fresh_defer().mode == "observe" and _defer_applies(defer, priority):
        observed, observe_problem = record_observe(defer, defer_id, defer_now())
        if observe_problem is not None:
            print(f"gate: warning: {observe_problem}; proceeding without the unit check",
                  flush=True)
        if observed:
            print(f"gate: observe: would defer on {', '.join(observed)} ({defer.source}); "
                  f"recorded in {observe_log_path(defer)}; not waiting "
                  "(#1489 gate-defer-patterns-and-observe)", flush=True)
            for blocker in observed:
                if blocker not in defer_ever:
                    defer_ever.append(blocker)
    try:
        defer_noted: tuple[str, ...] = ()
        defer_problem: str | None = None
        defer_began = time.time()
        while fresh_defer().mode != "observe" and _defer_applies(defer, priority):
            blockers, problem = defer_blockers(defer, defer_now())
            if problem is not None and problem != defer_problem:
                print(f"gate: warning: {problem}; proceeding without the unit check",
                      flush=True)
                defer_problem = problem
            if not blockers:
                break
            adm.note_deferred(defer_id, args.cls, command, blockers,
                              priority, priority_reason)
            key = tuple(blockers)
            if key != defer_noted:
                print(f"gate: deferred: waiting on {', '.join(blockers)} "
                      f"({defer.source}); this gate starts when they finish "
                      "(#1406 gate-defer-merge-queue)", flush=True)
                defer_noted = key
                for blocker in blockers:
                    if blocker not in defer_ever:
                        defer_ever.append(blocker)
            time.sleep(defer_poll)
        if defer_noted:
            defer_wait_s += time.time() - defer_began
            print("gate: deferral cleared; continuing to the preflight", flush=True)
    finally:
        adm.clear_deferred(defer_id)
    # #2062: the floor waits before anything expensive runs, and again
    # before the grant below. A nested gate belongs to a run already
    # admitted, and running gates are never touched.
    if not nested:
        try:
            waited, ever = _wait_memory_floor(mem_cls, mem_need, mem_need_source, mem_poll)
        except _MemoryFloorRefused as exc:
            print(f"gate: memory floor unusable for {_memory_error_persist_s():.0f}s "
                  f"({exc}); refusing the start (#2062)", flush=True)
            return 2
        memory_wait_s += waited
        memory_ever = memory_ever or ever
    if nested:
        preflight = "skipped: nested gate"
    elif rerun:
        preflight = "skipped: rerun"
    elif getattr(args, "skip_preflight", False):
        preflight = "skipped: --skip-preflight"
    else:
        # #3142: the checkout the preflight is about to measure, read before
        # the selection looks at it. run_preflight runs in _repo_root(), not
        # in the caller's cwd, so the refusal names that checkout. A passing
        # preflight throws this away: the admitted run reads its own identity
        # after its queue wait, which is the tree its command actually tests.
        preflight_started = time.time()
        preflight_root = _repo_root()
        preflight_identity, preflight_base, preflight_merge_base = _identity_at_start(
            preflight_root, base_ref)
        spool_facts = _measure_effective_base(
            spool_facts, preflight_root, base_ref, preflight_identity[0], command)
        # A commit or range preflights against its own base, the one
        # validate.py hands its children, not the default branch (#3242).
        change = _change_base(command, preflight_root)
        selected_base = base_ref or (change[1] if change else None)
        # $GATE_PREFLIGHT_COMMAND replaces the checks, so it needs no selection.
        steps, note = ((list(PREFLIGHT_STEPS), None) if os.environ.get("GATE_PREFLIGHT_COMMAND")
                       else preflight_selection(selected_base))
        if note:
            print(note, flush=True)
        spool_facts = {**spool_facts, "preflight_steps": list(steps)}
        passed, seconds, failed, shown = run_preflight(args.slice, steps, selected_base)
        if not passed:
            print(f"gate: preflight FAILED in {seconds:.0f}s, so this run was not queued; "
                  "fix these and run the gate again (--skip-preflight overrides, recorded):",
                  flush=True)
            for line in shown:
                print(line, flush=True)
            for step in failed:
                if step in PREFLIGHT_FIX_HINTS:
                    print(f"gate: preflight: {step}: {PREFLIGHT_FIX_HINTS[step]}", flush=True)
            identity_at_end = _tree_identity(preflight_root)
            # A run id of its own, so a later reader can name this refusal.
            # It's taken here and never before the preflight: an admitted
            # run's id is its ticket name, and ticket names are queue order,
            # so an id taken early would jump tickets queued meanwhile.
            _record_ledger(args, command, preflight_started, time.time(), PREFLIGHT_EXIT,
                           set(), set(failed), "FAILED", kind="preflight-refused",
                           preflight="failed", payload_started=False,
                           run_id=f"{time.time_ns()}-{uuid.uuid4().hex[:8]}",
                           identity_at_start=preflight_identity,
                           identity_at_end=identity_at_end,
                           base_sha_at_start=preflight_base,
                           merge_base_sha=preflight_merge_base,
                           invalid_reason=midrun_change(preflight_identity, identity_at_end),
                           base_ref=base_ref, spool_facts=spool_facts,
                           checkout=preflight_root,
                           defer_waiting=defer_ever, defer_wait_s=defer_wait_s,
                           disk=disk, disk_waiting=disk_ever, disk_wait_s=disk_wait_s,
                           memory_waiting=memory_ever, memory_wait_s=memory_wait_s, waits_measured=True)
            return PREFLIGHT_EXIT
        print(f"gate: preflight passed in {seconds:.0f}s ({', '.join(steps)})", flush=True)
        preflight = "passed"
    # #1262: a full gate queues only after the same tree passed locally.
    local_reason = getattr(args, "no_local_preflight", None)
    if nested or rerun or not _is_full_gate(command):
        local_preflight = "not-required"
    elif local_reason is not None:
        if not str(local_reason).strip():
            print("gate: --no-local-preflight needs a reason", flush=True)
            return 2
        local_preflight = f"skipped: --no-local-preflight {local_reason}"
        print(f"gate: local preflight skipped ({local_reason}); recorded in the ledger", flush=True)
    elif _fresh_local_pass(_repo_root()):
        local_preflight = "passed"
        print("gate: local preflight passed (fresh local validate pass for this tree)", flush=True)
    else:
        print("gate: local preflight FAILED: no fresh local validate pass for this tree; "
              "run `python3 scripts/validate.py --base github/main` locally first, "
              "or pass --no-local-preflight REASON (recorded in the ledger)", flush=True)
        now_s = time.time()
        # No identity here (#3142): a missing marker measured no tree, and a
        # row that named one would read as a verdict on it.
        _record_ledger(args, command, now_s, now_s, PREFLIGHT_EXIT, set(), set(),
                       "FAILED", kind="preflight-refused", preflight="local-preflight-missing",
                       local_preflight="missing", payload_started=False, base_ref=base_ref, spool_facts=spool_facts,
                       defer_waiting=defer_ever, defer_wait_s=defer_wait_s,
                       disk=disk, disk_waiting=disk_ever, disk_wait_s=disk_wait_s,
                       memory_waiting=memory_ever, memory_wait_s=memory_wait_s, waits_measured=True)
        return PREFLIGHT_EXIT
    _toolchain()  # before queueing, so no slot waits on a hanging rustc
    # #3485: the declaration the ticket carries, judged now. A pool that
    # appeared, moved or changed its numbers during deferral and the
    # preflight decides here, never-admissible included, and a pool
    # that's gone leaves the ticket inert rather than charging a ledger
    # nobody names any more. The parent snapshot only counts while its
    # process still lives.
    if live_parent is not None and not _alive(live_parent.get("pid")):
        live_parent = None
    disk, disk_problem = _disk_declaration(
        args.cls, getattr(args, "disk_need_bytes", None), live_parent)
    if disk_problem:
        print(f"gate: {disk_problem}; refusing the start (#3485)", flush=True)
        return 2
    _print_disk_declaration(disk)
    run_id, _ = adm.enqueue(
        args.cls, command, rerun or phase_marked,
        nested_phase=nested_phase, phase_priority_source=phase_mark_source,
        priority=priority, priority_reason=priority_reason,
        cross_differentials_opt_in=cross_opt_in and nested_phase,
        disk=disk,
    )
    queued_at = time.time()
    starvation = _starvation_warning(adm.tickets(), queued_at)
    if starvation:
        print(f"gate: {starvation}", flush=True)
    last_pos = -1
    blackout_noted: BlackoutWindow | None = None
    queue_defer_noted: tuple[str, ...] = ()
    queue_defer_began: float | None = None
    disk_noted: tuple[str, ...] = ()
    disk_began: float | None = None

    def _close_disk_wait() -> None:
        # A disk segment runs from the refused grant attempt until
        # another wait takes over or the grant lands, probes included:
        # the defer reload, its systemctl calls and the memory verdict
        # on the way to the next attempt are this gate waiting for disk,
        # not queueing, and closing at the loop top would spend
        # --wait-timeout one poll at a time (#3485). Only the probes
        # before the first refusal are queue time, since nothing had
        # named disk as the blocker yet.
        nonlocal disk_wait_s, disk_began
        disk_wait_s = _disk_wait_total(disk_wait_s, disk_began, time.time())
        disk_began = None

    def _clear_disk_noted() -> None:
        nonlocal disk_noted
        _close_disk_wait()
        if disk_noted:
            adm.set_disk_waiting(run_id, [])
            disk_noted = ()

    def _abandon_queued() -> None:
        # Every queue exit gives back a row the reserve already landed,
        # a commit that failed included (#3485).
        _close_disk_wait()
        error = adm.release_disk(run_id)
        if error:
            print(f"gate: warning: this queued gate's disk reservation "
                  f"couldn't be released ({error}); its bytes stay counted "
                  "in the pool ledger until reconcile (#3485)", flush=True)
        adm.finish(run_id)
        (state_dir() / "queue" / f"{run_id}.json").unlink(missing_ok=True)

    def _disk_at_exit() -> None:
        # The backstop for a signal or an ordinary exception anywhere
        # between the reserve landing and the run's own finally.
        if run_id in adm._disk_grants:
            error = adm.release_disk(run_id)
            print(f"gate: disk reservation for {run_id} "
                  + (f"couldn't be released at exit ({error}); its bytes "
                     "stay counted until reconcile" if error
                     else "released at exit") + " (#3485)", flush=True)
    atexit.register(_disk_at_exit)
    # #1489 observe: one would-have-deferred check before the grant, then
    # the queue proceeds without ever waiting on deferral.
    if fresh_defer().mode == "observe" and _defer_applies(defer, priority):
        observed, observe_problem = record_observe(defer, run_id, defer_now())
        if observe_problem is not None:
            print(f"gate: warning: {observe_problem}; proceeding without the unit check",
                  flush=True)
        if observed:
            print(f"gate: observe: would defer on {', '.join(observed)} ({defer.source}); "
                  f"recorded in {observe_log_path(defer)}; not waiting "
                  "(#1489 gate-defer-patterns-and-observe)", flush=True)
            for blocker in observed:
                if blocker not in defer_ever:
                    defer_ever.append(blocker)
    while True:
        # #1406: a signal that began during the preflight still defers the
        # start — the grant is the start. Deferral time never counts
        # against --wait-timeout (owner rule 346), so this check runs, and
        # can wait, before the timeout check below.
        if fresh_defer().mode != "observe" and _defer_applies(defer, priority):
            blockers, problem = defer_blockers(defer, defer_now())
            if problem is not None and problem != defer_problem:
                print(f"gate: warning: {problem}; proceeding without the unit check",
                      flush=True)
                defer_problem = problem
            if blockers:
                _clear_disk_noted()  # deferral owns the gate, not disk
                if queue_defer_began is None:
                    queue_defer_began = time.time()
                adm.set_defer_waiting(run_id, blockers)
                key = tuple(blockers)
                if key != queue_defer_noted:
                    print(f"gate: deferred: waiting on {', '.join(blockers)} "
                          f"({defer.source}); this gate starts when they finish "
                          "(#1406 gate-defer-merge-queue)", flush=True)
                    queue_defer_noted = key
                    for blocker in blockers:
                        if blocker not in defer_ever:
                            defer_ever.append(blocker)
                time.sleep(defer_poll)
                continue
        # #2064: clearance sits outside the branch above.  A reload can
        # remove the last configured signal (or switch to observe), so
        # the branch no longer runs -- the stale ticket field and the
        # deferral's time must still clear, or --wait-timeout counts
        # the deferral and gives up with 75.
        if queue_defer_noted:
            adm.set_defer_waiting(run_id, [])
            print("gate: deferral cleared; resuming the admission queue", flush=True)
            queue_defer_noted = ()
            if queue_defer_began is not None:
                defer_wait_s += time.time() - queue_defer_began
                queue_defer_began = None
        # #2062: memory freed or taken while queueing re-decides the
        # start; floor time never counts against --wait-timeout.
        if not nested:
            try:
                verdict = memory_verdict(mem_cls, mem_need)
            except Exception:
                verdict = {"admit": False}  # torn read: the wait below logs and rides it out
            if not verdict["admit"]:
                _clear_disk_noted()  # the memory floor owns the gate now
                try:
                    waited, ever = _wait_memory_floor(mem_cls, mem_need, mem_need_source, mem_poll)
                except _MemoryFloorRefused as exc:
                    print(f"gate: memory floor unusable for {_memory_error_persist_s():.0f}s "
                          f"({exc}); refusing the start (#2062)", flush=True)
                    _abandon_queued()
                    return 2
                memory_wait_s += waited
                memory_ever = memory_ever or ever
                continue
        timeout_now = time.time()
        if _wait_timeout_exceeded(
                args.wait_timeout, queued_at, timeout_now, defer_wait_s, memory_wait_s,
                _disk_wait_total(disk_wait_s, disk_began, timeout_now)):
            _abandon_queued()
            print(f"gate: gave up after {time.time() - queued_at:.0f}s in queue", flush=True)
            return 75
        # A ticket queued before a window begins keeps its place but is not
        # granted during the window: the grant is the start (#907).
        current = None if ignore else active_blackout(windows, blackout_now())
        if current is not None:
            _clear_disk_noted()  # the window owns the gate, not disk
            if blackout_noted is not current:
                nxt = current.next_start_after(blackout_now()).astimezone(current.tz)
                print(
                    f"gate: queued ticket waits out blackout {current.describe()}; "
                    f"starts resume {nxt:%Y-%m-%d %H:%M %Z}",
                    flush=True,
                )
                blackout_noted = current
            time.sleep(1.0)
            continue
        # #3485: the grant is where disk is judged, inside try_grant's
        # admission lock. A disk refusal keeps the ticket and its place
        # and records the current blockers on it, and everything from
        # that attempt until another wait takes over is disk time.
        attempt_began = time.time()
        if adm.try_grant(run_id, args.cls):
            _close_disk_wait()
            if disk_noted:
                print("gate: the disk pool admits this gate; continuing (#3485)",
                      flush=True)
                disk_noted = ()
            break
        if adm._last_disk_waiting:
            if disk_began is None:
                disk_began = attempt_began
            key = tuple(_disk_blocker_name(text) for text in adm._last_disk_waiting)
            if key != disk_noted:
                print(f"gate: disk-waiting: {'; '.join(adm._last_disk_waiting)} "
                      "(#3485)", flush=True)
                disk_noted = key
                for text in adm._last_disk_waiting:
                    if _disk_blocker_name(text) not in {
                            _disk_blocker_name(kept) for kept in disk_ever}:
                        disk_ever.append(text)
        else:
            _close_disk_wait()  # the class rules own it now; try_grant cleared it
            disk_noted = ()
        pos, running = adm.position(run_id)
        if pos != last_pos:
            print(f"gate: queued at position {pos} ({running} running, class={args.cls})", flush=True)
            last_pos = pos
        time.sleep(1.0)
    waited = time.time() - queued_at
    held_disk = adm._disk_grants.get(run_id)
    disk_reservation_id = held_disk[1] if held_disk is not None else None
    if disk_reservation_id and disk is not None:
        print(f"gate: disk admission: reserved {disk['disk_need_bytes']} bytes "
              f"from pool {disk['disk_pool_id']} ({disk['disk_pool_kind']}) as "
              f"reservation {disk_reservation_id}; released when this run "
              "finishes (#3485)", flush=True)
    # #3485: everything between the grant and the run's own finally is
    # wrapped, because an ordinary failure here — the evidence or log
    # directory meeting ENOSPC, say — would otherwise leave a live row
    # and a slot no run will ever give back. The cleanup below releases
    # both and lets the failure itself travel on.
    try:
        quota_cpus = host_cpu_quota_cpus()
        spool_facts = {**spool_facts, "granted_cpus": quota_cpus}
        command, evidence_dir, spool_facts = _evidence_dir_for(command, run_id, spool_facts)
        run_command, contained = _contained_command(command, run_id, quota_cpus, args.slice)
        print(f"gate: admitted after {waited:.0f}s (class={args.cls})", flush=True)
        if contained:
            print(f"gate: CPU containment: systemd scope agent-utils-gate-{run_id}, "
                  f"CPUQuota={quota_cpus * 100}% ({quota_cpus} CPUs), "
                  f"nice {CONTAINMENT_NICE} (#1254 gate-cpu-containment, #1370)",
                  flush=True)
        started = time.time()
        rc = 1
        passed_steps: set[str] = set()
        failed_steps: set[str] = set()
        incomplete_steps: set[str] = set()
        incomplete_details: dict[str, str] = {}
        verdict_word: str | None = None
        last_line = ""
        aborted: str | None = None
        previous = {sig: signal.getsignal(sig) for sig in _ABORT_SIGNALS}
        proc: subprocess.Popen[str] | None = None
        # #2078: this gate's durable step-log directory, outside the worktree.
        log_dir = gate_log_dir(run_id)
        print(f"gate: step logs kept in {log_dir} (recorded in the ledger, #2078)", flush=True)
        profile_env = _profile_environment(command, getattr(args, "ledger", None))
        if profile_env:
            print(f"gate: dagrun profiles go to {profile_env['DAGRUN_PROFILE_DIR']} "
                  "(beside the ledger, not this worktree)", flush=True)
        rss_peak_gib = 0.0
        # #2311: the checkout this run tests, read again when it ends.
        admitted_root = Path.cwd()
        identity_at_start, base_sha_at_start, merge_base_sha = _identity_at_start(
            admitted_root, base_ref)
        spool_facts = _measure_effective_base(
            spool_facts, admitted_root, base_ref, identity_at_start[0], command)
        custody = None
    except BaseException:
        error = adm.release_disk(run_id)
        if error:
            print(f"gate: warning: disk reservation {disk_reservation_id} "
                  f"couldn't be released after the grant's setup failed "
                  f"({error}); its bytes stay counted until reconcile "
                  "(#3485)", flush=True)
        try:
            adm.finish(run_id)
        except Exception:
            pass  # the setup failure is the one worth raising
        raise
    try:
        for sig in _ABORT_SIGNALS:
            signal.signal(sig, _raise_aborted)
        # Hold custody of the command's orphans (#2759): become a child
        # subreaper just before the command starts, so an orphan it leaves
        # reparents here instead of to the user service manager. The reaper
        # peeks with WNOWAIT and reaps only non-leader children, so it never
        # takes the command's status from the wait below; it stops at the
        # top of the finally, before this run's own helpers start.
        custody = _orphan_custody().OrphanCustody()
        custody.start()
        proc = subprocess.Popen(
            run_command,
            env=_child_environment(GATE_ADMISSION_RUN_ID=run_id, DAGRUN_LOG_DIR=str(log_dir),
                                   **profile_env, **_capped_environment(quota_cpus)),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            bufsize=1,
            # Its own process group, so an abort can stop the whole tree.
            preexec_fn=os.setpgrp,
        )
        custody.register_leader(proc.pid)
        assert proc.stdout is not None
        rss_sampled_at = 0.0
        for line in proc.stdout:
            # #2062 decay fallback sample: summed live RSS of the whole
            # process group, a few times a minute at most.
            if time.time() - rss_sampled_at > 5.0:
                rss_sampled_at = time.time()
                rss_peak_gib = max(rss_peak_gib, _group_rss_gib(proc.pid))
            sys.stdout.write(line)
            if line.strip():
                last_line = line
            match = _FAILED_STEP.search(line)
            if match:
                failed_steps.add(match.group(1))
            match = _INCOMPLETE_STEP.search(line)
            if match:
                incomplete_steps.add(match.group(1))
                incomplete_details[match.group(1)] = (
                    "learned-cap-oom" if "learned memory cap" in line else "other-kill")
            match = _PASSED_STEP.search(line)
            if match:
                passed_steps.add(match.group(1))
            match = _VERDICT.search(line)
            if match:
                verdict_word = match.group(1)
        rc = proc.wait()
    except _Aborted as exc:
        name = signal.Signals(exc.signum).name
        how = _stop_group(proc, _abort_grace(nested)) if proc is not None else "not started"
        aborted = f"{name}; run's process group {how}"
        rc = 128 + exc.signum
        print(f"gate: aborted by {aborted}", flush=True)
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
        if custody is not None:
            custody.stop()
        finished = time.time()
        identity_at_end = _tree_identity(Path.cwd())
        invalid_reason = midrun_change(identity_at_start, identity_at_end)
        if invalid_reason and rc == 0:
            rc = MIDRUN_CHANGE_EXIT
        # #2062 decay: the run's measured peak is the only peak the
        # next need estimate may read back. Prefer the scope cgroup's
        # memory.peak (every child at once); fall back to the sampled
        # sum of child RSS, then to the largest child's RSS. The
        # ledger says which source measured it.
        mem_peak_gib = _scope_peak_gib(run_id)
        mem_peak_source = "cgroup-peak" if mem_peak_gib is not None else None
        if mem_peak_gib is None and rss_peak_gib > 0:
            mem_peak_gib, mem_peak_source = round(rss_peak_gib, 3), "children-rss-sum"
        if mem_peak_gib is None:
            try:
                mem_peak_gib = round(
                    resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss / (1024.0 * 1024.0), 3)
                mem_peak_source = "children-max-rss"
            except Exception:
                mem_peak_gib = None
        # #3485: the command is over, aborted or not, so its bytes go back
        # before the slot does and before the evidence copy and prune no
        # other gate should wait on. A failed release never changes the
        # exit code: the bytes stay counted until reconcile, said loudly.
        disk_release_error = adm.release_disk(run_id)
        if disk_release_error:
            print(f"gate: warning: disk reservation {disk_reservation_id} couldn't "
                  f"be released ({disk_release_error}); its bytes stay counted "
                  "in the pool ledger until reconcile, and this gate's exit "
                  "code doesn't change (#3485)", flush=True)
        adm.finish(run_id)
        adm.record({"id": run_id, "class": args.cls, "command": command,
                    "queued_at": queued_at, "started_at": started,
                    "finished_at": finished, "wait_s": round(waited, 2),
                    "run_s": round(finished - started, 2), "exit_code": rc,
                    "rerun": rerun, "nested_phase": nested_phase,
                    "phase_priority": phase_mark_source,
                    "priority": priority, "priority_reason": priority_reason,
                    "defer_waiting": defer_ever, "defer_wait_s": round(defer_wait_s, 2),
                    "memory_waiting": memory_ever, "memory_wait_s": round(memory_wait_s, 2),
                    "memory_class": mem_cls, "memory_need_gib": mem_need,
                    **_disk_row_fields(disk, disk_ever, disk_wait_s,
                                       disk_reservation_id, disk_release_error),
                    "log_path": str(log_dir),
                    "memory_peak_gib": mem_peak_gib,
                    "memory_peak_source": mem_peak_source})
        # #2409: a red run's step logs, copied out before the prune below
        # can remove its log directory; in-process and best effort.
        evidence_path = keep_red_evidence(run_id, log_dir, failed_steps, incomplete_steps)
        # After the slot is released, so no other gate waits on it (#940). A
        # nested gate leaves it to its parent, which is still building.
        pruned = None if nested or getattr(args, "no_prune", False) else _prune_after_gate()
        if pruned is not None and last_line:
            # The run's verdict stays the log's last line (`tail -1 LOG`).
            sys.stdout.write(last_line if last_line.endswith("\n") else last_line + "\n")
            sys.stdout.flush()
        _record_ledger(args, command, started, finished, rc,
                       passed_steps, failed_steps, verdict_word, pruned, queued_at,
                       incomplete_steps=incomplete_steps, incomplete_details=incomplete_details, run_id=run_id,
                       preflight=preflight, aborted=aborted, rerun_flag=rerun, local_preflight=local_preflight,
                       nested_phase=nested_phase, phase_priority_source=phase_mark_source,
                       priority=priority, priority_reason=priority_reason,
                       defer_waiting=defer_ever, defer_wait_s=defer_wait_s,
                       memory_waiting=memory_ever, memory_wait_s=memory_wait_s,
                       memory_class=mem_cls, memory_need_gib=mem_need,
                       disk=disk, disk_waiting=disk_ever, disk_wait_s=disk_wait_s,
                       disk_reservation_id=disk_reservation_id,
                       disk_release_error=disk_release_error,
                       log_path=str(log_dir), evidence_path=evidence_path,
                       memory_peak_gib=mem_peak_gib, memory_peak_source=mem_peak_source,
                       identity_at_start=identity_at_start, identity_at_end=identity_at_end,
                       base_ref=base_ref, base_sha_at_start=base_sha_at_start, merge_base_sha=merge_base_sha, invalid_reason=invalid_reason,
                       # #3142: the process gate.py holds is the proof it
                       # has. An abort before the spawn leaves proc None,
                       # and so does a spawn that raised.
                       payload_started=proc is not None, evidence_dir=evidence_dir, spool_facts=spool_facts,
                       checkout=admitted_root, waits_measured=True)
        # Logs and evidence prune only now: the receipt above had to read
        # this run's journal and records before retention could take them.
        prune_gate_logs()
        # #2114: say at once when nothing red is news, so the
        # coordinator can waive without a solo rerun; name expired
        # entries that matched, so they get renewed or removed. #2536: a
        # listed step whose failure matches none of its signatures is news.
        _verdict = known_red_decide(set(failed_steps), log_dir=log_dir)
        _known, _unknown, _expired = _verdict.known, _verdict.unknown, _verdict.expired
        if _verdict.problem:
            print(f"gate: warning: {_verdict.problem}; no failure is labelled known-red "
                  "(#2536)", flush=True)
        for _step, _found in sorted(_verdict.match.items()):
            if _found["verdict"] == "new-signature":
                print(f"gate: {_step} is on the known-red list but failed in a NEW form "
                      f"(no signature matched), so it is not known-red: {_found['line']} "
                      "(#2536)", flush=True)
            elif _found["verdict"] == "no-text":
                print(f"gate: {_step} is on the known-red list but its failure text could not "
                      "be read, so it is not known-red (#2536)", flush=True)
        if failed_steps and not _unknown:
            print(f"gate: ONLY known-red steps failed ({', '.join(_known)}); "
                  "this row is labelled only-known-red in the ledger (#2114)", flush=True)
        if _expired:
            print(f"gate: warning: known-red entries for {', '.join(_expired)} have EXPIRED; "
                  "they no longer label a failure known-red — renew or remove them "
                  "in validation/known-red.toml (#2114)", flush=True)
    if invalid_reason:
        # Last, so `tail -1 LOG` shows it (#2311).
        print(f"gate: INVALID: {invalid_reason} while the command ran, so this run tested "
              "neither tree; its ledger row is invalid and no landing may use it; "
              f"gate the final tree again (exit {rc}, #2311)", flush=True)
    return rc


class _Aborted(Exception):
    """gate.py was told to stop while its command ran."""

    def __init__(self, signum: int) -> None:
        super().__init__(signum)
        self.signum = signum


_ABORT_SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)


def _raise_aborted(signum: int, _frame: object) -> None:
    raise _Aborted(signum)


def _abort_grace(nested: bool) -> float:
    try:
        grace = float(os.environ.get("GATE_ABORT_GRACE_S", "10"))
    except ValueError:
        grace = 10.0
    return max(grace, 0.0) * (1 if nested else 2)


def _group_alive(proc: subprocess.Popen[str]) -> bool:
    proc.poll()
    try:
        os.killpg(proc.pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def _stop_group(proc: subprocess.Popen[str], grace: float) -> str:
    """SIGTERM the command's process group, then SIGKILL what outlives `grace`."""

    for sig in _ABORT_SIGNALS:
        signal.signal(sig, signal.SIG_IGN)
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        return "already gone"
    deadline = time.time() + grace
    while time.time() < deadline:
        if not _group_alive(proc):
            return "stopped by SIGTERM"
        time.sleep(0.1)
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        return "stopped by SIGTERM"
    proc.wait()
    return f"SIGKILLed after {grace:.0f}s"


def _load_summary(log_dir: Path | None) -> dict[str, object]:
    """Per-gate host-load summary from the run journal (#2747).

    ``load1_min``/``load1_max`` are the exact extremes of every step's
    samples (from their start/end/min/max fields). ``load1_median`` is
    the median of the merged per-step ``load1_hist`` histograms
    (integer load1 buckets), so it is exact to one bucket and weighted
    by step samples, not by step count and not by wall time: parallel
    steps each contribute their own samples. It is null for journals
    written before histograms. ``hot_whole_run`` is true only when every
    sample is at or above :data:`HOT_LOAD1_THRESHOLD`, false when some
    sample is below it, and null when there is no usable sample
    (unknown). The summary covers step lifetimes only; preflight and
    gaps between steps are unsampled. A load problem never changes
    the gate's own result. Journal values are two-decimal strings;
    ledger values are numbers.
    """
    exact: list[float] = []
    hist: dict[int, int] = {}

    def _add(value: object) -> None:
        if isinstance(value, (str, int, float)):
            try:
                number = float(value)
            except ValueError:
                return
            if math.isfinite(number):
                exact.append(number)

    if log_dir is not None:
        try:
            with open(log_dir / "journal.jsonl", encoding="utf-8", errors="replace") as journal:
                for line in journal:
                    if '"load1_' not in line:
                        continue
                    try:
                        event = json.loads(line)
                    except ValueError:
                        continue
                    if not isinstance(event, dict):
                        continue
                    csv = event.get("load1_hist")
                    if isinstance(csv, str) and csv:
                        for part in csv.split(","):
                            bucket_text, _, count_text = part.partition(":")
                            try:
                                bucket, count = int(bucket_text), int(count_text)
                            except ValueError:
                                continue
                            if 0 <= bucket <= 4096 and count > 0:
                                hist[bucket] = hist.get(bucket, 0) + count
                    for key in ("load1_start", "load1_end", "load1_min", "load1_max"):
                        _add(event.get(key))
        except OSError:
            exact, hist = [], {}
    if not exact and not hist:
        return {"load1_min": None, "load1_median": None, "load1_max": None,
                "hot_whole_run": None}
    median: float | None = None
    if hist:
        total = sum(hist.values())
        rank = (total + 1) // 2
        seen = 0
        for bucket in sorted(hist):
            seen += hist[bucket]
            if seen >= rank:
                median = float(bucket)
                break
        if exact and median is not None:
            # Buckets floor their samples, so the bucket median can sit
            # just outside the exact extremes; keep it inside them.
            median = min(max(median, min(exact)), max(exact))
    return {
        "load1_min": round(min(exact), 2) if exact else None,
        "load1_median": median,
        "load1_max": round(max(exact), 2) if exact else None,
        "hot_whole_run": (min(exact) >= HOT_LOAD1_THRESHOLD) if exact else None,
    }


SPOOL_SCHEMA = "agent-utils-gate-spool/v1"
SPOOL_KEEP = 500
SPOOL_MAX_BYTES = 64 * 1024 * 1024
SPOOL_PLAN_MAX_BYTES = 1024 * 1024
# Environment buckets from the #3146 design. Modelled variables travel by
# value in the entry, relevant ones by presence, and admission machinery
# doesn't appear at all.
_SPOOL_MODELLED_ENV = (
    "AGENT_UTILS_INCLUDE_DISABLED", "AGENT_UTILS_CROSS_IN_MAIN_PHASE",
    "AGENT_UTILS_CROSS_DIFFERENTIALS", "GATE_CPU_QUOTA_CPUS",
    "VALIDATE_MAX_STEPS", "VALIDATE_MAX_CPUS",
    "GATE_MEMORY_CLASS", "GATE_MEMORY_NEED_GIB",
)
_SPOOL_PRESENT_ENV = (
    "VALIDATE_DAGRUN_FLAGS", "GATE_PREFLIGHT_COMMAND", "GATE_KNOWN_RED",
    "GATE_KNOWN_RED_TODAY", "GATE_CPU_CONTAINMENT", "AGENT_UTILS_NPM",
    "AGENT_UTILS_NODE_DIST_URL", "npm_config_registry",
)
_VALIDATE_ENV_KEYS = ("AGENT_UTILS_NPM", "AGENT_UTILS_NODE_DIST_URL", "npm_config_registry")


def _validate_env_facts() -> dict[str, object]:
    """Validate.env keys beside a hash of their values, never the values."""
    config = os.environ.get("XDG_CONFIG_HOME") or str(
        Path(os.environ.get("HOME") or "~").expanduser() / ".config")
    try:
        text = (Path(config) / "agent-utils" / "validate.env").read_text(encoding="utf-8")
    except OSError:
        return {"keys": [], "values_sha256": None}
    values: dict[str, str] = {}
    for raw in text.splitlines():
        key, sep, value = raw.strip().partition("=")
        if sep and key.strip() in _VALIDATE_ENV_KEYS:
            values[key.strip()] = value.strip()
    if not values:
        return {"keys": [], "values_sha256": None}
    canonical = json.dumps(values, sort_keys=True, separators=(",", ":")).encode()
    return {"keys": sorted(values), "values_sha256": hashlib.sha256(canonical).hexdigest()}


def _modelled_environment() -> dict[str, object]:
    """Modelled values only when they match their grammar and bounds.

    A switch is 0 or 1 and a count is a bounded number. Anything else is
    named as invalid without its value, so a lane can't smuggle free text
    into a typed field through an environment variable."""
    modelled: dict[str, str] = {}
    invalid: list[str] = []
    for key in _SPOOL_MODELLED_ENV:
        raw = os.environ.get(key)
        if raw is None:
            continue
        if key == "GATE_MEMORY_CLASS":
            ok = raw in ("heavy", "light")
        elif key.startswith("AGENT_UTILS_"):
            ok = raw in ("0", "1")
        else:
            try:
                ok = 0 < float(raw) <= 100000
            except ValueError:
                ok = False
        (modelled.__setitem__(key, raw) if ok and len(raw) <= 32 else invalid.append(key))
    return {"modelled": modelled, "invalid": invalid}


def _spool_root(args: argparse.Namespace) -> Path:
    raw = os.environ.get("GATE_SPOOL_ROOT")
    if raw:
        return Path(raw).expanduser()
    return ledger_path(getattr(args, "ledger", None)).parent / "gate-spool"


def _validate_facts(command: list[str], base_ref: str | None) -> dict[str, object]:
    """Whether this is this checkout's validate.py, and its effective base.

    Recognition is by resolved script identity, and it runs before the
    preflight so a refusal carries the same facts an admitted run does."""
    if (_validate_script_index(command) is None or "--list" in command
            or "--json" in command or "--self-test" in command):
        return {}
    base_ref, base_sha = _effective_base(command, base_ref, Path.cwd())
    merge_base = None
    if base_sha:
        try:
            done = subprocess.run(["git", "merge-base", "HEAD", base_sha],
                                  cwd=Path.cwd(), capture_output=True, text=True, timeout=10)
            merge_base = done.stdout.strip() if done.returncode == 0 else None
        except Exception:
            merge_base = None
    return {
        "recognised_validate": True,
        "effective_base": base_ref,
        "effective_base_ref_sha": base_sha,
        "effective_merge_base_sha": merge_base,
        "evidence_unavailable": None,
        "duplicate_options": [name for name in ("--base", "--evidence-dir")
                              if len(_command_options(command, name)) > 1],
    }


def _measure_effective_base(
        facts: dict[str, object], root: Path, base_ref: str | None,
        head: str | None, command: list[str] | None = None) -> dict[str, object]:
    """The effective base beside the tree it belongs to (#3182).

    Recognition runs early, but a queue wait can move the ref and the
    checkout. Refreshing here, with nulls on failure, keeps the bound
    base and tree from different moments. A refusal never ran validate,
    so this pins the would-be validate base as request identity.
    """
    if facts.get("recognised_validate") is not True:
        return facts
    # The command rides along, or a commit or range would lose the base it
    # named at exactly the refresh that's meant to pin it (#3242).
    effective, base_sha = _effective_base(command or [], base_ref, root)
    merge_base = None
    if head and base_sha:
        try:
            done = subprocess.run(["git", "merge-base", head, base_sha], cwd=root,
                                  capture_output=True, text=True, timeout=10)
            merge_base = done.stdout.strip() if done.returncode == 0 else None
        except Exception:
            merge_base = None
    return {**facts, "effective_base": effective,
            "effective_base_ref_sha": base_sha,
            "effective_merge_base_sha": merge_base}


def _evidence_dir_for(
        command: list[str], run_id: str, facts: dict[str, object] | None = None,
) -> tuple[list[str], Path | None, dict[str, object]]:
    """Give a recognised validate.py command an evidence directory (#3147).

    Only this checkout's own validate.py qualifies, so a test's fake script
    of the same name never gains a flag it doesn't know. A command that
    already names one keeps it. Gate.py creates the directory itself first,
    so a full or unwritable disk costs the plan rather than the gate."""
    facts = dict(facts if facts is not None else _validate_facts(command, _command_base(command)))
    if facts.get("recognised_validate") is not True:
        return command, None, facts
    named_dirs = _command_options(command, "--evidence-dir")
    if named_dirs:
        return command, Path(named_dirs[-1]).expanduser(), facts
    directory = gate_log_root().parent / "gate-evidence" / run_id
    try:
        inside = directory.resolve().is_relative_to(_repo_root().resolve())
        if inside:
            facts["evidence_unavailable"] = "inside-checkout"
            return command, None, facts
        directory.mkdir(parents=True, mode=0o700)
    except OSError as error:
        facts["evidence_unavailable"] = f"cannot-create: {error.__class__.__name__}"
        return command, None, facts
    return [*command, "--evidence-dir", str(directory)], directory, facts

def _spool_run(
    args: argparse.Namespace, command: list[str], row: dict[str, object],
    evidence_dir: Path | None, facts: dict[str, object] | None = None,
) -> None:
    """One bounded spool entry beside the ledger (#3147). Best effort.

    Nothing reads this yet. A week of entries is what tells the translator
    what lanes actually run, which is the data its refusals and the plan
    size cap both need, so the spool lands before any reader does."""
    if os.environ.get("GATE_SPOOL") == "off":
        return
    root = _spool_root(args)
    root.mkdir(parents=True, exist_ok=True, mode=0o700)
    root.chmod(0o700)
    run_id = row.get("run_id")
    spool_id = run_id if isinstance(run_id, str) and run_id else (
        f"{time.time_ns()}-{uuid.uuid4().hex[:8]}")
    # One identity for the entry, its receipt, and any request translated
    # from it (#3182 validate-default-base-identity). Validate defaults
    # --base to origin/main, a commit or range names its own base, and
    # the facts above resolved that exact base beside the tree, so
    # filling a missing base from them pins the base validate would
    # resolve rather than guessing. The ledger row
    # keeps its own meaning; only the spool copy is bound. A rerun
    # inherits the rescued run's base only when that entry is still in
    # the spool and names the same head and tree.
    bound = dict(row)
    facts = dict(facts or {})
    if facts.get("recognised_validate") is True and not bound.get("base_ref_sha"):
        for field, fact in (("base", "effective_base"),
                            ("base_ref_sha", "effective_base_ref_sha"),
                            ("merge_base_sha", "effective_merge_base_sha")):
            bound[field] = facts.get(fact)
    elif (getattr(args, "rerun", False) and bound.get("kind") == "exclusive-rerun"
          and isinstance(getattr(args, "rescues", None), str)
          and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", args.rescues)
          and ".." not in args.rescues and not bound.get("base_ref_sha")):
        def _sha(value: object) -> bool:
            return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None
        try:
            rescued = json.loads((root / f"{args.rescues}.json").read_text(encoding="utf-8"))
            rescued_id = rescued.get("identity") if isinstance(rescued, dict) else None
            receipt_id = ((rescued.get("receipt") or {}).get("identity")
                          if isinstance(rescued, dict) else None)
        except (OSError, UnicodeError, json.JSONDecodeError, AttributeError):
            rescued, rescued_id, receipt_id = None, None, None
        if (isinstance(rescued, dict) and rescued.get("schema") == SPOOL_SCHEMA
                and rescued.get("run_id") == args.rescues
                and isinstance(rescued_id, dict)
                and all(_sha(bound.get(f)) and _sha(rescued_id.get(f))
                        and bound[f] == rescued_id[f]
                        for f in ("head_sha", "tree_at_start"))
                and _sha(rescued_id.get("base_ref_sha"))
                and (not isinstance(receipt_id, dict) or all(
                    not receipt_id.get(f) or receipt_id[f] == rescued_id.get(f)
                    for f in ("head_sha", "tree_at_start", "base_ref_sha", "merge_base_sha")))):
            for field in ("base", "base_ref_sha", "merge_base_sha"):
                bound[field] = rescued_id.get(field)
            facts["identity_from_rescued_run"] = args.rescues
    plan: object = None
    plan_unavailable: str | None = None
    if evidence_dir is not None:
        plan_path = evidence_dir / "plan.json"
        try:
            size = plan_path.stat().st_size
            if size > SPOOL_PLAN_MAX_BYTES:
                # One huge plan mustn't prune itself, or the history beside it.
                plan_unavailable = f"oversized:{size}"
            else:
                plan = json.loads(plan_path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError) as error:
            plan_unavailable = f"unreadable:{error.__class__.__name__}"
    entry = {
        "schema": SPOOL_SCHEMA,
        "spool_id": spool_id,
        "run_id": run_id,
        "kind": row.get("kind"),
        "argv": list(command),
        "cwd": str(Path.cwd()),
        "gate_options": {
            "class": getattr(args, "cls", None),
            "rerun": bool(getattr(args, "rerun", False)),
            "priority": row.get("priority"),
            "priority_reason": row.get("priority_reason"),
            "wait_timeout": getattr(args, "wait_timeout", None),
            "skip_preflight": bool(getattr(args, "skip_preflight", False)),
            "no_local_preflight": getattr(args, "no_local_preflight", None),
            "memory_class": row.get("memory_class"),
            "memory_need_gib": row.get("memory_need_gib"),
            # #3485: what the caller stated, beside the row's judged need.
            "disk_need_bytes": getattr(args, "disk_need_bytes", None),
            "disk_pool_id": row.get("disk_pool_id"),
        },
        "environment": {
            **_modelled_environment(),
            "present": [k for k in _SPOOL_PRESENT_ENV if k in os.environ],
            "validate_env": _validate_env_facts(),
        },
        "identity": {field: bound.get(field) for field in (
            "head_sha", "tree_at_start", "tree_at_end", "head_sha_at_end",
            "base", "base_ref_sha", "merge_base_sha")},
        "head_tree_sha": _git_rev_parse(f"{row.get('head_sha')}^{{tree}}", Path.cwd())
        if row.get("head_sha") else None,
        "evidence_dir": str(evidence_dir) if evidence_dir else None,
        "log_path": row.get("log_path"),
        "gate_date": _known_red_today().isoformat(),
        "granted_cpus": (facts or {}).get("granted_cpus") or (
            host_cpu_quota_cpus() if row.get("preflight") in ("passed", "failed") else None),
        "rescues_run_id": getattr(args, "rescues", None),
        "plan": plan,
        "plan_unavailable": plan_unavailable,
        "spool_facts": facts or {},
        "ledger_row": row,
    }
    # The receipt builds now, before retention can take the journal and
    # records (#3145). Cohort ids stay null: they're the sampler's frozen
    # decision, not a fact this run knows.
    try:
        receipt_module = _sibling_module("validate_receipt")
        entry["receipt"] = receipt_module.build_receipt(
            bound, venue="local", evidence_dir=evidence_dir,
            granted_cpus=entry["granted_cpus"] if isinstance(entry["granted_cpus"], int) else None,
            known_red_date=str(entry["gate_date"]),
            rescues_run_id=getattr(args, "rescues", None))
        entry["receipt_unavailable"] = None
    except Exception as error:
        entry["receipt"] = None
        entry["receipt_unavailable"] = str(error)[:512]
    with (root / ".lock").open("a+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        temporary = root / f".{spool_id}.{os.getpid()}.tmp"
        temporary.write_text(json.dumps(entry, sort_keys=True) + "\n", encoding="utf-8")
        temporary.chmod(0o600)
        os.replace(temporary, root / f"{spool_id}.json")
        _prune_spool(root)


def _counter_value(value: object) -> int:
    return value if isinstance(value, int) and not isinstance(value, bool) else 0


def _spool_counters(root: Path) -> dict[str, object]:
    """Stored counters, sanitised: this file sits in a state directory,
    so a hand-edited or torn value shouldn't crash every later gate."""
    try:
        raw = json.loads((root / "counters.json").read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError):
        return {}
    if not isinstance(raw, dict):
        return {}
    counters: dict[str, object] = {}
    for key, value in raw.items():
        if isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= 10**9:
            counters[str(key)[:128]] = value
        elif isinstance(value, dict):
            counters[str(key)[:128]] = {
                str(k)[:64]: v for k, v in list(value.items())[:64]
                if isinstance(v, int) and not isinstance(v, bool) and 0 <= v <= 10**9}
    return counters


def _write_spool_counters(root: Path, counters: dict[str, object]) -> None:
    temporary = root / f".counters.{os.getpid()}.tmp"
    temporary.write_text(json.dumps(counters, sort_keys=True) + "\n", encoding="utf-8")
    temporary.chmod(0o600)
    os.replace(temporary, root / "counters.json")


def _spool_stratum(kind: object, verdict: object) -> str:
    kinds = {"gate", "exclusive-rerun", "preflight-refused"}
    verdicts = {"pass", "fail", "partial", "aborted", "invalid"}
    return (f"{kind if kind in kinds else 'other'}:"
            f"{verdict if verdict in verdicts else 'other'}")


def _prune_spool(root: Path) -> None:
    """Bounded retention with the drops counted, never silent."""
    entries = sorted(root.glob("*.json"),
                     key=lambda p: (p.stat().st_mtime, p.name), reverse=True)
    entries = [p for p in entries if p.name != "counters.json"]
    keep: list[Path] = []
    dropped: list[Path] = []
    total = 0
    for path in entries:
        size = path.stat().st_size
        if len(keep) < SPOOL_KEEP and total + size <= SPOOL_MAX_BYTES:
            keep.append(path)
            total += size
        else:
            dropped.append(path)
    if not dropped:
        return
    counters = _spool_counters(root)
    # Gate writers evict at the cap, under the same lock they wrote with.
    by_stratum = counters.get("dropped_bounds_by_stratum")
    by_stratum = dict(by_stratum) if isinstance(by_stratum, dict) else {}
    for path in dropped:
        try:
            old = json.loads(path.read_text(encoding="utf-8"))
            row = old.get("ledger_row") if isinstance(old, dict) else {}
            stratum = _spool_stratum(old.get('kind'), (row or {}).get('verdict'))
        except (OSError, UnicodeError, json.JSONDecodeError, AttributeError):
            stratum = "unreadable"
        by_stratum[stratum] = int(by_stratum.get(stratum, 0)) + 1
    counters["dropped_bounds_by_stratum"] = by_stratum
    counters["dropped_bounds"] = _counter_value(counters.get("dropped_bounds")) + len(dropped)
    _write_spool_counters(root, counters)
    for path in dropped:
        path.unlink(missing_ok=True)


_TOOLCHAIN: dict[str, str | None] | None = None


def _toolchain() -> dict[str, str | None]:
    """Tool versions for the ledger, measured once (#3246).

    A mypy red can't be attributed without knowing which mypy ran, and
    cold or warm can't be answered from target bytes alone. Best effort
    throughout: a missing tool records null measured before queueing where there is a queue; refusals measure at ledger write.
    The Python here is gate.py's own interpreter, which is also the one
    it hands validate.py in the drop-in spelling.
    """
    global _TOOLCHAIN
    if _TOOLCHAIN is not None:
        return _TOOLCHAIN
    from importlib import metadata
    found: dict[str, str | None] = {
        "python": platform.python_version(), "host": platform.node()}
    for name in ("mypy", "pytest", "PyYAML", "setuptools", "playwright"):
        try:
            found[name.lower()] = metadata.version(name)
        except Exception:
            found[name.lower()] = None
    for name in ("rustc", "cargo"):
        try:
            done = subprocess.run([name, "--version"], capture_output=True,
                                  text=True, timeout=5)
            found[name] = done.stdout.strip().splitlines()[0] if done.returncode == 0 \
                and done.stdout.strip() else None
        except Exception:
            found[name] = None
    _TOOLCHAIN = found
    return found


def _record_ledger(
    args: argparse.Namespace,
    command: list[str],
    started: float,
    finished: float,
    rc: int,
    passed_steps: set[str],
    failed_steps: set[str],
    verdict_word: str | None,
    pruned: dict[str, int | None] | None = None,
    queued: float | None = None,
    *,
    kind: str | None = None,
    preflight: str | None = None,
    aborted: str | None = None,
    rerun_flag: bool = False,
    local_preflight: str | None = None,
    nested_phase: bool = False,
    phase_priority_source: str | None = None,
    priority: str | None = None,
    priority_reason: str | None = None,
    defer_waiting: list[str] | None = None,
    defer_wait_s: float = 0.0,
    memory_waiting: bool = False,
    memory_wait_s: float = 0.0,
    memory_class: str | None = None,
    memory_need_gib: float | None = None,
    disk: dict[str, object] | None = None,
    disk_waiting: list[str] | None = None,
    disk_wait_s: float = 0.0,
    disk_reservation_id: str | None = None,
    disk_release_error: str | None = None,
    log_path: str | None = None,
    memory_peak_gib: float | None = None,
    memory_peak_source: str | None = None,
    incomplete_steps: set[str] | None = None,
    incomplete_details: dict[str, str] | None = None,
    run_id: str | None = None,
    identity_at_start: tuple[str | None, str | None] | None = None,
    identity_at_end: tuple[str | None, str | None] | None = None,
    base_ref: str | None = None,
    base_sha_at_start: str | None = None,
    merge_base_sha: str | None = None,
    invalid_reason: str | None = None,
    evidence_path: str | None = None,
    payload_started: bool = False,
    evidence_dir: Path | None = None,
    spool_facts: dict[str, object] | None = None,
    checkout: Path | None = None,
    waits_measured: bool = False,
) -> None:
    """Append one durable ledger line for the finished run (#827). Best effort:
    a ledger failure must never change the gate's own result. `queued_utc` and
    `wait_s` record the time spent in the queue before admission, which
    `started_utc` alone cannot show. `preflight` says whether the preflight
    passed or why it was skipped; a run it refused is a `preflight-refused`
    line, which stats counts apart from gates. Identity is only what the
    caller measured (#3142): this writer doesn't read git itself, because a
    checkout it found at write time isn't evidence about the run."""

    try:
        _known_red = known_red_decide(set(failed_steps),
                                      log_dir=Path(log_path) if log_path else None)
        base = base_ref
        verdict = "aborted" if aborted else {"OK": "pass", "PASS": "pass", "PARTIAL": "partial", "FAILED": "fail", "FAIL": "fail"}.get(
            verdict_word or "", "pass" if rc == 0 else "fail"
        )
        if invalid_reason:
            # #2311: the run tested neither the start tree nor the end tree.
            verdict = "invalid"
        # #2401: one outcome per step in the row, failure first, so a
        # landing tool can credit exactly the steps a rerun ran green.
        incomplete = set(incomplete_steps or []) - failed_steps
        passed = set(passed_steps) - failed_steps - incomplete
        start_head, start_tree = identity_at_start or (None, None)
        end_head, end_tree = identity_at_end or (None, None)
        if kind is None:
            # A shared-class rerun (#1260) is still a rerun in the ledger.
            kind = "exclusive-rerun" if (args.cls == "exclusive" or rerun_flag) else "gate"
        counts: dict[str, dict[str, int]] = {}
        if log_path:
            try:
                for raw in (Path(log_path) / "journal.jsonl").read_text(errors="replace").splitlines():
                    try:
                        event = json.loads(raw)
                    except ValueError:
                        continue
                    if isinstance(event, dict) and event.get("event") == "step_end" and event.get("step"):
                        counts[str(event["step"])] = {
                            k: int(event[k]) for k in ("tests_started", "tests_completed")
                            if str(event.get(k, "")).isdigit()}
            except (OSError, ValueError):
                pass
        line = {
            "run_id": run_id,
            "queued_utc": _utc(queued) if queued is not None else None,
            "wait_s": round(started - queued, 2) if queued is not None else None,
            "started_utc": _utc(started),
            "finished_utc": _utc(finished),
            "base": base,
            "base_sha": merge_base_sha or base_sha_at_start,
            "base_ref_sha": base_sha_at_start,
            "merge_base_sha": merge_base_sha,
            "tree_sha": start_tree,
            "head_at_finish": end_head,
            # #2311: the head the run started on, when it was read.
            "head_sha": start_head,
            "head_sha_at_start": start_head,
            "tree_at_start": start_tree,
            "head_sha_at_end": end_head,
            "tree_at_end": end_tree,
            "base_sha_at_start": base_sha_at_start,
            "invalid_reason": invalid_reason,
            "selection": "selected" if "--selected" in " ".join(command) else "full",
            "kind": kind,
            "steps": len(passed) + len(failed_steps),
            "passed_steps": sorted(passed),
            "failed_steps": sorted(failed_steps),
            "incomplete_steps": sorted(incomplete),
            "incomplete_details": {x: {"reason": (incomplete_details or {}).get(x, "other-kill"),
                                       **counts.get(x, {})} for x in sorted(incomplete)},
            "suite_incomplete": bool(incomplete),
            "known_red_steps": _known_red.known,
            "only_known_red": bool(failed_steps) and not _known_red.unknown,
            "known_red_match": _known_red.match,
            "known_red_list_blob": _known_red.blob,
            "rerun_passed": (rc == 0) if kind == "exclusive-rerun" else None,
            "verdict": verdict,
            "exit_code": rc,
            "blackout_ignored": bool(getattr(args, "ignore_blackout", False)),
            "preflight": preflight,
            "preflight_steps": (spool_facts or {}).get("preflight_steps"),
            "local_preflight": local_preflight,
            # #3142: whether the gated command's process ever existed.
            "payload_started": payload_started,
            "aborted": aborted,
            "rerun": rerun_flag,
            "nested_phase": nested_phase,
            "phase_priority": phase_priority_source,
            "priority": priority,
            "priority_reason": priority_reason,
            "defer_waiting": defer_waiting or [],
            "defer_wait_s": round(defer_wait_s, 2),
            "waits_measured": waits_measured,
            "memory_waiting": memory_waiting,
            "memory_wait_s": round(memory_wait_s, 2),
            "memory_class": memory_class,
            "memory_need_gib": memory_need_gib,
            # #3485: the pool, need, wait and reservation this run held.
            **_disk_row_fields(disk, disk_waiting or [], disk_wait_s,
                               disk_reservation_id, disk_release_error),
            "log_path": log_path,
            # #2409: the red steps' kept logs; null when green or not kept.
            "evidence_path": evidence_path,
            "memory_peak_gib": memory_peak_gib,
            "memory_peak_source": memory_peak_source,
            "target_bytes_before": (pruned or {}).get("target_bytes_before"),
            "target_bytes_after": (pruned or {}).get("target_bytes_after"),
            "host_bytes_before": (pruned or {}).get("host_bytes_before"),
            "host_bytes_after": (pruned or {}).get("host_bytes_after"),
            "trim_exit": (pruned or {}).get("trim_exit"),
            # #3391: image file systems that wouldn't sync, so an unsettled
            # host_bytes_after doesn't read as a settled one (null before it).
            "host_sync_failures": (pruned or {}).get("host_sync_failures"),
            # #2747: host load over the run, from the journal (nulls
            # when the runner recorded no usable sample).
            **_load_summary(Path(log_path) if log_path else None),
            "toolchain": _toolchain(),
            "checkout": str(checkout) if checkout is not None else None,
        }
        path = ledger_path(getattr(args, "ledger", None))
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a") as fh:
            fh.write(json.dumps(line, sort_keys=True) + "\n")
        try:
            _spool_run(args, command, line, evidence_dir, spool_facts or {})
        except Exception as error:
            # A busy or full host mustn't vanish from the counters. The
            # counter itself is best effort, since the disk that refused
            # the entry may refuse it too.
            print(f"gate: request spool failed: {error}", flush=True)
            try:
                root = _spool_root(args)
                root.mkdir(parents=True, exist_ok=True, mode=0o700)
                with (root / ".lock").open("a+") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX)
                    counters = _spool_counters(root)
                    key = "spool_failures:" + _spool_stratum(
                        line.get('kind'), line.get('verdict'))
                    counters[key] = _counter_value(counters.get(key)) + 1
                    _write_spool_counters(root, counters)
            except Exception:
                pass
    except Exception:
        pass


def _defer_waiting(data: dict[str, object]) -> list[str]:
    value = data.get("defer_waiting")
    return [str(item) for item in value] if isinstance(value, list) else []


def _defer_status_lines(prefix: str) -> list[str]:
    """What deferral is configured and in force right now (#1406), for
    `status` and `queue`: fail-closed hold problems ride in the blocker
    labels, a malformed defer file names itself, and a broken systemctl
    probe is a warning, never a silent pass."""

    try:
        settings = defer_settings()
    except DeferConfigError as exc:
        return [f"{prefix}: defer config unusable: {exc}; a new gate would refuse (exit 2)"]
    if not (settings.patterns or settings.holds_dir or settings.shared_holds_dir
            or settings.quiet_command):
        return [f"{prefix}: no deferral configured ({settings.source}); "
                f"defer mode: {settings.mode}"]
    try:
        now = defer_now()
        blockers, problem = defer_blockers(settings, now)
        findings = defer_hold_findings(settings, now)
    except DeferConfigError as exc:
        return [f"{prefix}: defer config unusable: {exc}; a new gate would refuse (exit 2)"]
    signals = []
    if settings.patterns:
        signals.append(f"unit patterns {list(settings.patterns)!r}")
    if settings.excludes:
        signals.append(f"excluded {list(settings.excludes)!r}")
    if settings.holds_dir:
        signals.append(f"holds dir {settings.holds_dir}")
    if settings.shared_holds_dir:
        signals.append(f"shared holds dir {settings.shared_holds_dir}")
    if settings.quiet_command:
        signals.append(f"quiet command {settings.quiet_command!r}")
    lines = [
        f"{prefix}: deferral ({settings.source}): {', '.join(signals)}; "
        f"mode: {settings.mode}; "
        f"owner defers: {settings.owner_defers}; "
        + (f"observe log: {observe_log_path(settings)}; " if settings.mode == "observe" else "")
        + (f"{len(blockers)} blocker(s) in force: {', '.join(blockers)}"
           if blockers else "no blocker in force")
    ]
    if problem is not None:
        lines.append(f"{prefix}: warning: {problem}; gates proceed without the unit check")
    for finding in findings:
        if finding.status in ("active", "exempt", "expired", "malformed", "missing-marker"):
            parts = [f"hold {finding.name}: {finding.status}"]
            if finding.owner:
                parts.append(f"owner {finding.owner}")
            if finding.reason:
                parts.append(f"reason {finding.reason}")
            if finding.remaining_seconds is not None:
                parts.append(f"{int(finding.remaining_seconds)}s remaining")
            if finding.detail and finding.status != "active":
                parts.append(finding.detail)
            suffix = " (exempt for this gate owner)" if finding.status == "exempt" else ""
            lines.append(f"{prefix}: {', '.join(parts)}{suffix} (#1521)")
    return lines


def _disk_status_lines(prefix: str) -> list[str]:
    """Whether disk admission is on (#3485), for `status` and `queue`.
    No pool file is one lstat and no import; a malformed file, a
    dangling symlink included, names itself here the way it would refuse
    a start, since a status that called it off would hide why nothing
    can queue."""
    if not _disk_pool_file_present():
        return [f"{prefix}: disk admission off ({_disk_pool_file_path()} absent) (#3485)"]
    try:
        pool_file = _load_disk_pool_file(_pool_admission())
    except Exception as exc:
        return [f"{prefix}: disk pool file unusable: {exc}; "
                "a new gate would refuse (exit 2) (#3485)"]
    if pool_file is None:
        return [f"{prefix}: disk admission off ({_disk_pool_file_path()} absent) (#3485)"]
    pools = getattr(pool_file, "pools", ()) or ()
    named = ", ".join(f"{pool.id} ({pool.kind})" for pool in pools)
    return [f"{prefix}: disk admission on ({_disk_pool_file_path()}"
            + (f"; pools: {named}" if named else "") + ") (#3485)"]


def _disk_ticket_text(data: dict[str, object]) -> str:
    """One ticket's or run's disk facts, or nothing where no pool matched
    it — an older client's ticket included (#3485)."""
    if not data.get("disk_pool_id"):
        return ""
    if data.get("disk_exempt"):
        return f"disk pool {data['disk_pool_id']}: {data['disk_exempt']}"
    text = (f"disk pool {data['disk_pool_id']} ({data.get('disk_pool_kind')}), "
            f"need {data.get('disk_need_bytes')} bytes")
    if data.get("disk_reservation_id"):
        text += f", reservation {data['disk_reservation_id']}"
    return text


def show_status(args: argparse.Namespace) -> int:
    adm = Admission(state_dir(), args.slots)
    adm._locked()
    try:
        adm._reap()
        ticket_data = [d for _, d in adm.tickets()]
        queue = [(str(d["id"]), str(d["class"])) for d in ticket_data]
        run_data, unusable = adm.run_records()
        runs = [(str(d["id"]), str(d.get("class"))) for d in run_data]
        deferred_data = adm.deferred()
    finally:
        adm._unlocked()
    rows = adm.history()
    cutoff = time.time() - 24 * 3600
    recent = [r for r in rows if float(str(r.get("finished_at", 0))) >= cutoff]
    waits = sorted(float(str(r["wait_s"])) for r in recent if "wait_s" in r)
    print(f"gate status: {len(runs)} running {runs}, {len(queue)} queued {queue}")
    for path, why in unusable:
        print(f"gate status: unreadable run record {path} ({why}): "
              f"{UNUSABLE_RUN_EFFECT}; {UNUSABLE_RUN_CLEAR} (#2660)")
    try:
        hold = active_hold()
    except HoldError:
        hold = None
    print(f"gate status: admission hold active {_hold_text(hold)} (#1370)"
          if hold else "gate status: no admission hold")
    for data in run_data + ticket_data:
        if _is_owner_ticket(data):
            state = "running" if data in run_data else "queued"
            print(f"gate status: owner priority {state} {data.get('id')} "
                  f"({data.get('priority_reason')})")
    for line in _defer_status_lines("gate status"):
        print(line)
    for line in _disk_status_lines("gate status"):
        print(line)
    now_s = time.time()
    for data in deferred_data:
        print(f"gate status: deferred {data.get('id')} class={data.get('class')} "
              f"waiting on {', '.join(_defer_waiting(data)) or 'unknown blocker'} "
              f"for {_age_text(now_s - _float_or(data.get('queued_at'), now_s))}: "
              f"{_command_summary(data)}")
    for data in ticket_data:
        waiting = _defer_waiting(data)
        if waiting:
            print(f"gate status: deferred {data.get('id')} queued, waiting on "
                  f"{', '.join(waiting)}")
        disk_blockers = _disk_waiting(data)
        if disk_blockers:
            print(f"gate status: disk-waiting {data.get('id')} queued, "
                  f"{_disk_ticket_text(data)}, waiting on "
                  f"{'; '.join(disk_blockers)} (#3485)")
    for data in run_data:
        if data.get("disk_reservation_id"):
            print(f"gate status: disk reservation held by {data.get('id')} "
                  f"running, {_disk_ticket_text(data)} (#3485)")
    cap, problem = host_slot_cap()
    print(f"gate status: shared slots {adm.effective_slots()}"
          + (f" (host cap {cap} from {slots_config_path()})" if cap is not None else
             f" (no host cap; {slots_config_path()} absent)")
          + (f"; {problem}" if problem else ""))
    print(f"gate status: {len(recent)} finished in 24h "
          f"({len(recent) / 24.0:.1f}/hour), "
          f"median wait {(waits[len(waits) // 2] if waits else 0):.0f}s, "
          f"max wait {(waits[-1] if waits else 0):.0f}s")
    return 0


def _float_or(value: object, default: float = 0.0) -> float:
    try:
        return float(str(value))
    except (TypeError, ValueError):
        return default


def _age_text(seconds: float) -> str:
    seconds = max(seconds, 0.0)
    if seconds < 90:
        return f"{seconds:.0f}s"
    if seconds < 5400:
        return f"{seconds / 60:.0f}m"
    return f"{seconds / 3600:.1f}h"


def _command_list(data: dict[str, object]) -> list[str]:
    command = data.get("command")
    return [str(word) for word in command] if isinstance(command, list) else []


def _command_summary(data: dict[str, object]) -> str:
    command = _command_list(data)
    selected = _selected_steps(command)
    if selected:
        summary = "--selected " + ",".join(selected)
    elif command:
        summary = shlex.join(command)
    else:
        summary = "(no command recorded)"
    return summary if len(summary) <= 160 else summary[:157] + "..."


def _is_stale_disabled_phase(data: dict[str, object]) -> bool:
    """A queued, unstarted exclusive phase over only the five cross
    differentials disabled by default (#1249): a marked nested phase, or
    an inferred pre-mark phase (never an explicit --rerun, which keeps
    `rerun` set with no phase mark). A ticket validate.py marked as a
    deliberate `--cross-differentials` opt-in is never stale."""
    if data.get("class") != "exclusive" or data.get("cross_differentials_opt_in"):
        return False
    if not data.get("nested_phase") and (data.get("rerun") or not _is_inferred_phase(data)):
        return False
    selected = _selected_steps(_command_list(data))
    return bool(selected) and all(
        step in DISABLED_CROSS_DIFFERENTIAL_STEPS for step in selected)


def _is_inferred_phase(data: dict[str, object]) -> bool:
    """A ticket from before phase marks that validate.py's exclusive phase
    would have written: an exclusive dagrun at --max-steps 1 over the
    cross.* gate-exclusive steps."""
    if data.get("class") != "exclusive" or data.get("nested_phase"):
        return False
    command = _command_list(data)
    selected = _selected_steps(command)
    max_one = any(
        command[i] == "--max-steps" and i + 1 < len(command) and command[i + 1] == "1"
        for i in range(len(command))
    )
    return bool(max_one and selected and all(step.startswith("cross.") for step in selected))


def _ticket_label(data: dict[str, object]) -> str:
    if data.get("interleave_selected"):
        return "interleave (oldest non-owner, admitted next after owner admissions)"
    if _is_interleave_marked(data):
        return f"interleave-marked normal ticket ({data.get('priority_reason')})"
    if data.get("priority") == "owner":
        return f"owner priority ({data.get('priority_reason')})"
    if data.get("nested_phase"):
        if data.get("rerun"):
            return f"nested exclusive phase (rerun-tier mark on, {data.get('phase_priority')})"
        return "nested exclusive phase (unmarked)"
    if data.get("rerun_promoted"):
        return "--rerun ticket (promoted by the fair lane after its wait, #2085)"
    if data.get("rerun"):
        return "--rerun ticket"
    if _is_inferred_phase(data):
        return "inferred gate-exclusive phase (ticket predates phase marks)"
    return f"{data.get('class')} ticket"


def _why_ahead(ahead: dict[str, object], ticket: dict[str, object]) -> str:
    ahead_tier, ticket_tier = _tier(ahead), _tier(ticket)
    if ahead_tier < ticket_tier:
        if ahead_tier < 0:
            return "interleave (oldest non-owner after owner admissions)"
        return "owner tier" if ahead_tier == 0 else "rerun tier"
    if ahead_tier == 0:
        return "FIFO within owner tier"
    if ahead.get("rerun") and ticket.get("rerun"):
        return "FIFO within rerun tier"
    return "FIFO"


def show_queue(args: argparse.Namespace) -> int:
    try:
        windows = load_blackout_windows(getattr(args, "blackout_config", None))
        now = blackout_now()
    except BlackoutConfigError as exc:
        print(f"gate: {exc}", flush=True)
        return 2
    adm = Admission(state_dir(), args.slots)
    adm._locked()
    try:
        adm._reap()
        tickets = adm.tickets()
        runs, unusable = adm.run_records()
        deferred_data = adm.deferred()
    finally:
        adm._unlocked()
    enabled, source = phase_priority()
    after, after_source = interleave_after()
    print(f"gate queue: {len(runs)} running, {len(tickets)} queued (grant order)")
    for path, why in unusable:
        print(f"gate queue: unreadable run record {path} ({why}): "
              f"{UNUSABLE_RUN_EFFECT}; {UNUSABLE_RUN_CLEAR} (#2660)")
    print(f"gate queue: phase priority {'on' if enabled else 'off'} ({source})")
    print(f"gate queue: interleave after {after} consecutive owner admission(s) "
          f"({after_source}); oldest non-owner admitted next (#1219)")
    cap, problem = host_slot_cap()
    print(f"gate queue: shared slots {adm.effective_slots()}"
          + (f" (host cap {cap} from {slots_config_path()})" if cap is not None else
             f" (no host cap; {slots_config_path()} absent)")
          + (f"; {problem}" if problem else ""))
    blackout = active_blackout(windows, now)
    if blackout is not None:
        nxt = blackout.next_start_after(now).astimezone(blackout.tz)
        print(f"gate queue: blackout {blackout.describe()}: no gate may start; "
              f"starts resume {nxt:%Y-%m-%d %H:%M %Z}")
    for line in _defer_status_lines("gate queue"):
        print(line)
    for line in _disk_status_lines("gate queue"):
        print(line)
    now_s = time.time()
    for data in deferred_data:
        print(f"gate queue: deferred {data.get('id')} class={data.get('class')} "
              f"waiting on {', '.join(_defer_waiting(data)) or 'unknown blocker'} "
              f"for {_age_text(now_s - _float_or(data.get('queued_at'), now_s))} "
              f"cwd={data.get('cwd') or '-'}: "
              f"{_command_summary(data)}")
    warning = _starvation_warning(tickets, now_s)
    if warning:
        print(f"gate queue: {warning}")
    for run in runs:
        print(f"gate queue: running {run.get('id')} class={run.get('class')} "
              f"for {_age_text(now_s - _float_or(run.get('started_at'), now_s))} "
              f"cwd={run.get('cwd') or '-'}: "
              f"{_command_summary(run)}")
        if _disk_ticket_text(run):
            print(f"gate queue:   {_disk_ticket_text(run)} (#3485)")
    for index, (_, data) in enumerate(tickets):
        run_id = str(data.get("id"))
        print(f"gate queue: #{index + 1} {run_id} class={data.get('class')} "
              f"{_ticket_label(data)}, queued "
              f"{_age_text(now_s - _float_or(data.get('queued_at'), now_s))} ago "
              f"cwd={data.get('cwd') or '-'}: "
              f"{_command_summary(data)}")
        waiting = _defer_waiting(data)
        if waiting:
            print(f"gate queue:   deferred: waiting on {', '.join(waiting)}")
        disk_blockers = _disk_waiting(data)
        if _disk_ticket_text(data):
            print(f"gate queue:   {_disk_ticket_text(data)} (#3485)")
        if disk_blockers:
            print(f"gate queue:   disk-waiting: {'; '.join(disk_blockers)}")
        if not getattr(args, "explain", False):
            continue
        if blackout is not None:
            print("gate queue:   blocked by blackout (see above)")
        elif waiting:
            print("gate queue:   blocked by deferral (see above); starts when it clears")
        else:
            blockers = adm.grant_blockers(run_id, str(data.get("class")), tickets, runs,
                                          unusable)
            if not blockers and disk_blockers:
                print("gate queue:   blocked by disk admission (see above); "
                      "the class rules already admit it, and it starts when "
                      "the pool can sell its need (#3485)")
            elif not blockers:
                print("gate queue:   admissible now; waiting only for its own poll")
            for kind, blocker, reason in blockers:
                blocker_id = str(blocker.get("id"))
                if kind == "ticket":
                    print(f"gate queue:   blocked by ticket {blocker_id} ahead "
                          f"({_why_ahead(blocker, data)})")
                elif reason == "unusable":
                    print(f"gate queue:   blocked by an unreadable run record "
                          f"{blocker.get('path')} ({blocker.get('unusable')})")
                elif reason == "slots-full":
                    print(f"gate queue:   blocked by a full shared box "
                          f"({len(runs)}/{adm.effective_slots()} slots in use): "
                          f"running {blocker_id}")
                else:
                    print(f"gate queue:   blocked by running {blocker_id} "
                          f"(class={blocker.get('class')}, running "
                          f"{_age_text(now_s - _float_or(blocker.get('started_at'), now_s))})")
        if data.get("nested_phase") or _is_inferred_phase(data):
            ahead = tickets[:index]
            starved = sum(
                1 for _, other in ahead
                if other.get("rerun")
                and _float_or(other.get("queued_at")) > _float_or(data.get("queued_at"))
            )
            if starved:
                print(f"gate queue:   starvation: {starved} rerun ticket(s) queued after "
                      "this ticket are ahead of it")
    return 0


def _parse_since(text: str) -> float:
    match = re.fullmatch(r"(\d+)([hd])", text)
    if match:
        hours = int(match.group(1)) * (24 if match.group(2) == "d" else 1)
        return time.time() - hours * 3600
    return dt.datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def show_stats(args: argparse.Namespace) -> int:
    path = ledger_path(getattr(args, "ledger", None))
    rows: list[dict[str, object]] = []
    if path.exists():
        for raw in path.read_text(errors="replace").splitlines():
            try:
                row = json.loads(raw)
            except json.JSONDecodeError:
                continue
            if isinstance(row, dict):
                rows.append(row)
    since = _parse_since(args.since) if args.since else 0.0
    rows = [
        row for row in rows
        if dt.datetime.fromisoformat(
            str(row.get("finished_utc", "1970-01-01T00:00:00Z")).replace("Z", "+00:00")
        ).timestamp() >= since
    ]
    aborted = [row for row in rows if row.get("verdict") == "aborted"]
    # #2311: a run whose tree changed mid-run tested nothing; counted apart.
    invalid = [row for row in rows if row.get("verdict") == "invalid"]
    gates = [row for row in rows if row.get("kind") == "gate"
             and row.get("verdict") not in ("aborted", "invalid")]
    reruns = [row for row in rows if row.get("kind") == "exclusive-rerun"
              and row.get("verdict") not in ("aborted", "invalid")]
    passed = sum(1 for row in gates if row.get("verdict") == "pass")
    partial = sum(1 for row in gates if row.get("verdict") == "partial")
    rate = f"{100.0 * (passed + partial) / len(gates):.1f}%" if gates else "n/a"
    failures: Counter[str] = Counter()
    for row in gates:
        steps = row.get("failed_steps")
        if isinstance(steps, list):
            failures.update(str(step) for step in steps)
    print(f"gate stats: {len(gates)} first-run gate(s), {passed} pass, {partial} partial, "
          f"{len(gates) - passed - partial} fail; first-run pass rate {rate} "
          f"({args.since or 'all time'}, ledger {path})")
    print(f"gate stats: {sum(1 for r in reruns if r.get('rerun_passed'))}/{len(reruns)} "
          "exclusive rerun(s) passed")
    owners = [row for row in rows if row.get("priority") == "owner"]
    if owners:
        print(f"gate stats: {len(owners)} owner-priority run(s) (#1180 fast-track)")
    if aborted:
        print(f"gate stats: {len(aborted)} run(s) aborted by a signal (not counted as first runs)")
    if invalid:
        print(f"gate stats: {len(invalid)} run(s) invalid: HEAD or tree changed mid-run "
              "(not counted as first runs, #2311)")
    refused = sum(1 for row in rows if row.get("kind") == "preflight-refused")
    skipped = sum(1 for row in rows if row.get("preflight") == "skipped: --skip-preflight")
    if refused or skipped:
        print(f"gate stats: preflight refused {refused} run(s) before they queued; "
              f"{skipped} run(s) passed --skip-preflight")
    waits = sorted(float(w) for w in (row.get("wait_s") for row in rows)
                   if isinstance(w, (int, float)))
    if waits:
        print(f"gate stats: queue wait over {len(waits)} run(s): median "
              f"{waits[len(waits) // 2] / 60:.1f} min, max {waits[-1] / 60:.1f} min, "
              f"total {sum(waits) / 3600:.1f} h")
    only_known = [row for row in gates if row.get("only_known_red")]
    if only_known:
        print(f"gate stats: {len(only_known)} gate(s) failed ONLY on known-red steps "
              "(#2114; waivable at once, no solo rerun)")
    for step, count in failures.most_common(10):
        print(f"gate stats: failing step {step}: {count}")
    # #2317: a step whose latest selected gates all ended NO_RESULT.
    history: dict[str, list[dict[str, object]]] = {}
    seen_runs: set[str] = set()
    ordered = []
    for row in sorted(gates + reruns, key=lambda r: str(r.get("finished_utc", ""))):
        ident = str(row.get("run_id") or row.get("log_path") or row.get("finished_utc"))
        if ident not in seen_runs:
            seen_runs.add(ident); ordered.append(row)
    for row in ordered:
        selected: set[str] = set()
        for key in ("passed_steps", "failed_steps", "incomplete_steps"):
            value = row.get(key)
            if isinstance(value, list):
                selected.update(str(x) for x in value)
        for step in selected:
            history.setdefault(step, []).append(row)
    for step in sorted(history):
        streak = []
        for row in reversed(history[step]):
            # Untyped ledger JSON: preserve membership semantics, including
            # the TypeError a truthy scalar raised before this narrowing.
            incomplete = row.get("incomplete_steps") or []
            if not isinstance(incomplete, (list, str, dict)):
                raise TypeError("incomplete_steps is not a container")
            if step in incomplete:
                streak.append(row)
            else:
                break
        if len(streak) >= 2:
            ids = ",".join(str(r.get("run_id") or r.get("log_path") or r.get("finished_utc")) for r in streak)
            heads = ",".join(str(r.get("head_sha", "")) for r in streak)
            print(f'HEALTH: repeated-no-result stale age_secs=NA threshold_secs=0 detail="step={step} gates={ids} heads={heads}"')
    return 0


# ------------------------------------------------- cargo target pruning (#940)
#
# Every slot keeps its own cargo targets, and they grow with every build: a test
# binary, rlib or incremental cache built for a configuration nothing builds any
# more stays on disk under its old hash forever. After each gate, prune what no
# current build can reuse, under cargo's own locks.
#
# The slot filesystems are mounted noatime, so a read leaves no trace, and cargo
# rewrites nothing for a fresh unit: a file's age says when it was BUILT, not
# whether it is still used. So the unit, not the file, is the grain, and use is
# read off cargo's fingerprint graph. Each built unit has a fingerprint directory
# (.fingerprint/<pkg>-<hash>/ in the old layout, build/<pkg>/<hash>/fingerprint/
# in cargo 1.100's per-unit layout; a target built by both holds both, #3001
# cargo-build-dir-layout) holding its fingerprint (16 hex digits, the u64
# little-endian) and a JSON record whose "deps" name each dependency's
# fingerprint, which links the units into one graph either way. A unit nothing
# depends on is a root (a test binary, a binary, an example, a lone library).
# Roots that are the same target in the same
# configuration (target, profile and mode, features, compile kind, flags) and
# differ only in what they were linked against are builds of one target at
# different times, or alternatives two cargo commands need (one package seen
# through two feature unifications). The newest is kept. Older ones are kept too
# when built within the keep window of the newest with the same compiler, since
# two commands that both still run rebuild their variants within minutes of each
# other. Every unit a kept root reaches is kept, so a dependency built once and
# never touched since lives as long as something uses it, however old its files.
# Everything else goes: a new-layout unit's own build/<pkg>/<hash>/ directory,
# an old unit's deps/, build/, examples/ and .fingerprint/ entries. Uplifted
# files stay either way. Units built in the last hour are always kept, whatever
# the graph says.
#
# Incremental caches never decide freshness (cargo does not consult them), so
# dropping one costs at most a slower next compile of that crate, never a
# rebuild of a fresh unit. Per crate name the newest is kept, and the others go
# once untouched for the keep window.
#
# Safety while cargo runs in the same slot: a target dir is pruned only while
# this process holds cargo's own locks on every profile dir in it, taken without
# waiting. A busy target dir is skipped and reported; a cargo starting meanwhile
# blocks for the few seconds the prune takes. A fingerprint record that does not
# parse skips its target dir rather than guess. A finished gate prunes only its
# own checkout's target dirs; `gate prune` only reports unless given --apply,
# and reaches another checkout only with --other-checkouts.

PRUNE_KEEP_HOURS = 24.0
PRUNE_RECENT_SECONDS = 3600.0
_CARGO_LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
_UNIT_ENTRY = re.compile(r"-([0-9a-f]{16})(?:\.|$)")
_UNIT_HASH = re.compile(r"[0-9a-f]{16}")
_UNIT_DIRS = ("deps", "build", "examples", ".fingerprint")


def _is_target_root(path: Path) -> bool:
    return (path / ".rustc_info.json").is_file() or (path / "CACHEDIR.TAG").is_file()


def _real_dir(path: Path) -> bool:
    return path.is_dir() and not path.is_symlink()


def _layout_children(path: Path) -> list[Path]:
    try:
        return sorted(path.iterdir())
    except OSError:
        return []


def _new_unit_dirs(profile: Path) -> Iterator[tuple[str, Path]]:
    """Cargo 1.100's units in *profile*, as ``(<pkg>-<hash>, build/<pkg>/<hash>)``.

    A depth-bounded two-level scan of ``build/``: the hash is exactly sixteen
    lowercase hex digits and the unit holds a real ``fingerprint/`` or
    ``out/``, so a stray or empty ``build/`` (and the old layout's
    ``build/<pkg>-<hash>/out``, where ``out`` is no hash) yields nothing.
    Symlinked layout directories are never followed: what this scan names is
    what a prune may delete.
    """

    build = profile / "build"
    if not _real_dir(build):
        return
    for package in _layout_children(build):
        if not _real_dir(package):
            continue
        for unit in _layout_children(package):
            if not _UNIT_HASH.fullmatch(unit.name) or not _real_dir(unit):
                continue
            if (unit / "fingerprint").is_symlink() or (unit / "out").is_symlink():
                continue
            if _real_dir(unit / "fingerprint") or _real_dir(unit / "out"):
                yield f"{package.name}-{unit.name}", unit


def target_dirs(top: Path) -> dict[Path, list[Path]]:
    """Cargo target dirs at or below *top* (rs/target holds nested ones such as
    rs/target/validation-tests), each with its profile dirs. A profile dir holds
    .fingerprint or a build/<pkg>/<hash> unit, and sits in its target dir, or
    one level down in a --target triple dir."""

    found: dict[Path, list[Path]] = {}
    top_depth = len(top.parts)
    for dirpath, dirs, _files in os.walk(top):
        here = Path(dirpath)
        if (".fingerprint" in dirs and _real_dir(here / ".fingerprint")) or (
                "build" in dirs and next(_new_unit_dirs(here), None) is not None):
            parent = here.parent
            root = parent if _is_target_root(parent) or parent == top else parent.parent
            found.setdefault(root, []).append(here)
            dirs.clear()
        elif len(here.parts) - top_depth >= 4:
            dirs.clear()
    return {root: sorted(profiles) for root, profiles in sorted(found.items())}


def _tree_bytes(path: Path) -> int:
    total = 0
    for dirpath, _dirs, files in os.walk(path):
        for name in files:
            try:
                total += os.lstat(os.path.join(dirpath, name)).st_blocks * 512
            except OSError:
                pass
    return total


def _lock_profiles(profiles: list[Path]) -> list[int] | None:
    """Cargo's locks on every profile dir, all or nothing, never waiting."""

    held: list[int] = []
    for profile in profiles:
        for name in _CARGO_LOCKS:
            path = profile / name
            if not path.exists():
                continue
            try:
                fd = os.open(path, os.O_RDWR)
            except OSError:
                _unlock(held)
                return None
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                os.close(fd)
                _unlock(held)
                return None
            held.append(fd)
    return held


def _unlock(held: list[int]) -> None:
    for fd in held:
        os.close(fd)


@dataclasses.dataclass
class _Unit:
    profile: Path
    name: str
    mtime: float
    fingerprint_dir: Path
    #: A new-layout unit's exact directory; empty for an old unit, whose
    #: entries are found by hash across the old unit directories.
    removal_paths: tuple[Path, ...] = ()
    record: dict[str, object] | None = None
    stems: tuple[str, ...] = ()
    fingerprints: frozenset[int] = frozenset()


class _UnreadableFingerprint(Exception):
    pass


def _load_unit(profile: Path, name: str, unit_dir: Path, fingerprint_dir: Path,
               removal_paths: tuple[Path, ...] = ()) -> _Unit:
    records = sorted(fingerprint_dir.glob("*.json")) if _real_dir(fingerprint_dir) else []
    if not records:
        # Cargo empties a unit's fingerprint when it starts rebuilding it, so an
        # empty one is a build that failed or was killed: cargo rebuilds it anyway.
        # The new layout also pre-creates a doctest unit as an empty out/ with no
        # fingerprint/ at all, which is the same record-less unit.
        return _Unit(profile, name, unit_dir.stat().st_mtime, fingerprint_dir, removal_paths)
    try:
        record = json.loads(records[0].read_text())
    except (OSError, ValueError) as exc:
        raise _UnreadableFingerprint(f"{records[0]}: {exc}") from exc
    if not isinstance(record, dict) or not isinstance(record.get("deps"), list):
        raise _UnreadableFingerprint(f"{records[0]}: no deps list")
    fingerprints: set[int] = set()
    for path in records:
        try:
            fingerprints.add(int.from_bytes(bytes.fromhex(path.with_suffix("").read_text().strip()), "little"))
        except (OSError, ValueError):
            pass
    return _Unit(profile, name, max(p.stat().st_mtime for p in records), fingerprint_dir,
                 removal_paths, record, tuple(p.stem for p in records), frozenset(fingerprints))


def _profile_units(profile: Path) -> list[_Unit]:
    """Every unit in *profile*, both layouts in one pass (#3001 cargo-build-dir-layout)."""

    units: list[_Unit] = []
    old = profile / ".fingerprint"
    if _real_dir(old):
        units += [_load_unit(profile, d.name, d, d)
                  for d in _layout_children(old) if _real_dir(d)]
    units += [_load_unit(profile, name, d, d / "fingerprint", (d,))
              for name, d in _new_unit_dirs(profile)]
    return units


def _dep_fingerprints(unit: _Unit) -> list[int]:
    assert unit.record is not None
    deps = unit.record["deps"]
    assert isinstance(deps, list)
    try:
        return [int(dep[3]) for dep in deps]
    except (TypeError, ValueError, IndexError) as exc:
        raise _UnreadableFingerprint(f"{unit.fingerprint_dir}: deps {exc}") from exc


def _dead_units(units: list[_Unit], now: float, keep_s: float) -> list[_Unit]:
    by_fingerprint: dict[int, list[int]] = {}
    for index, unit in enumerate(units):
        for value in unit.fingerprints:
            by_fingerprint.setdefault(value, []).append(index)
    edges: dict[int, set[int]] = {}
    depended_on: set[int] = set()
    for index, unit in enumerate(units):
        if unit.record is None:
            continue
        targets = {t for value in _dep_fingerprints(unit) for t in by_fingerprint.get(value, [])}
        edges[index] = targets
        depended_on |= targets
    groups: dict[tuple[object, ...], list[int]] = {}
    for index, unit in enumerate(units):
        if unit.record is None or index in depended_on:
            continue
        r = unit.record
        key = (unit.profile, unit.stems, r.get("features"), r.get("target"), r.get("profile"),
               r.get("compile_kind"), json.dumps(r.get("rustflags")), r.get("config"))
        groups.setdefault(key, []).append(index)
    keep = [i for i, unit in enumerate(units) if now - unit.mtime < PRUNE_RECENT_SECONDS]
    for members in groups.values():
        newest = units[max(members, key=lambda i: units[i].mtime)]
        assert newest.record is not None
        for i in members:
            unit = units[i]
            assert unit.record is not None
            if (unit is newest or (unit.record.get("rustc") == newest.record.get("rustc")
                                   and newest.mtime - unit.mtime <= keep_s)):
                keep.append(i)
    live: set[int] = set()
    while keep:
        index = keep.pop()
        if index not in live:
            live.add(index)
            keep.extend(edges.get(index, ()))
    return [unit for i, unit in enumerate(units) if i not in live]


def _stale_incremental(profiles: list[Path], now: float, keep_s: float) -> list[Path]:
    stale: list[Path] = []
    for profile in profiles:
        crates: dict[str, list[tuple[float, Path]]] = {}
        incremental = profile / "incremental"
        if not _real_dir(incremental):
            continue
        for path in incremental.iterdir():
            if path.is_dir() and not path.is_symlink():
                crates.setdefault(path.name.rsplit("-", 1)[0], []).append((path.stat().st_mtime, path))
        for dirs in crates.values():
            dirs.sort()
            stale += [path for mtime, path in dirs[:-1] if now - mtime > keep_s]
    return stale


@dataclasses.dataclass
class PruneResult:
    root: Path
    units: int = 0
    incremental: int = 0
    freed: int = 0
    skipped: str | None = None


def _remove(path: Path) -> None:
    if path.is_dir() and not path.is_symlink():
        shutil.rmtree(path, ignore_errors=True)
    else:
        path.unlink(missing_ok=True)


def prune_target_root(root: Path, profiles: list[Path], *, now: float | None = None,
                      keep_hours: float = PRUNE_KEEP_HOURS, dry_run: bool = False) -> PruneResult:
    """Prune one cargo target dir under cargo's locks; see the section comment."""

    now = time.time() if now is None else now
    keep_s = keep_hours * 3600.0
    result = PruneResult(root)
    held = [] if dry_run else _lock_profiles(profiles)
    if held is None:
        result.skipped = "cargo is using it"
        return result
    try:
        try:
            units = [unit for profile in profiles for unit in _profile_units(profile)]
            dead = _dead_units(units, now, keep_s)
        except _UnreadableFingerprint as exc:
            result.skipped = f"unreadable fingerprint {exc}"
            return result
        # A new-layout unit is self-contained, so it deletes exactly its own
        # directory; only an old unit is gathered by hash. A new package
        # directory is never an old unit's entry, whatever its name ends in.
        doomed: list[Path] = [path for unit in dead for path in unit.removal_paths]
        new_packages = {path.parent for unit in units for path in unit.removal_paths}
        for profile in profiles:
            hashes = {u.name.rsplit("-", 1)[-1] for u in dead
                      if u.profile == profile and not u.removal_paths}
            if not hashes:
                continue
            for sub in _UNIT_DIRS:
                folder = profile / sub
                if _real_dir(folder):
                    for entry in _layout_children(folder):
                        match = _UNIT_ENTRY.search(entry.name)
                        if match and match.group(1) in hashes and entry not in new_packages:
                            doomed.append(entry)
        incremental = _stale_incremental(profiles, now, keep_s)
        result.units, result.incremental = len(dead), len(incremental)
        for path in doomed + incremental:
            result.freed += _tree_bytes(path) if path.is_dir() and not path.is_symlink() else path.lstat().st_blocks * 512
            if not dry_run:
                _remove(path)
    finally:
        _unlock(held)
    return result


def default_prune_dirs() -> list[Path]:
    """This checkout's own cargo target dirs, and never another's;
    $GATE_PRUNE_TARGETS=off disables the prune."""

    if os.environ.get("GATE_PRUNE_TARGETS", "").strip().lower() in {"0", "off", "no", "false"}:
        return []
    repo = Path(__file__).resolve().parent.parent
    return [repo / "rs" / "target", repo / "vibe-talk" / "target"]


def _loop_device(path: Path, sysfs_root: Path = Path("/sys/dev/block")) -> int | None:
    """*path*'s block device number when that device is a loop, else None.
    This asks the kernel what the device is and nothing about the file
    behind it, so it still answers where host_allocation can't: a backing
    file attached under a path this mount namespace doesn't hold, or one
    whose size no longer matches the device. A btrfs subvolume doesn't
    answer either, since the kernel gives each one an anonymous device
    number and the shared image underneath never appears in sysfs under
    it; #3391 gate-prune-sync leaves that model unsynced on purpose,
    because its superblock is shared and syncing it would charge every
    neighbour again."""

    try:
        device = os.stat(path).st_dev
    except OSError:
        return None
    sysfs = sysfs_root / f"{os.major(device)}:{os.minor(device)}"
    return device if (sysfs / "loop").is_dir() else None


def _loop_sysfs(path: Path, sysfs_root: Path = Path("/sys/dev/block")) -> Path | None:
    device = _loop_device(path, sysfs_root)
    if device is None:
        return None
    return sysfs_root / f"{os.major(device)}:{os.minor(device)}"


def host_allocation(path: Path) -> tuple[Path, int] | None:
    """The host file backing *path*'s file system and the bytes the host has
    allocated to it, when that file system is a loop-mounted image (a slot);
    else None. Bytes freed inside an image reach the host only once they are
    discarded or trimmed, so the target dir's own size can fall while the host
    gains nothing.

    The kernel names the backing file by the path it was attached with, which
    can differ from this process's view of the same file (another mount
    namespace); a path ending in the same components below one of *path*'s
    ancestors, of exactly the device's size, is taken as that file."""

    sysfs = _loop_sysfs(path)
    if sysfs is None:
        return None
    try:
        backing = Path((sysfs / "loop" / "backing_file").read_text().strip())
        size = int((sysfs / "size").read_text().strip()) * 512
    except (OSError, ValueError):
        return None
    tail = backing.parts[1:]
    candidates = [backing] + [ancestor.joinpath(*tail[k:])
                              for ancestor in path.resolve().parents for k in range(1, len(tail))]
    for candidate in candidates:
        try:
            st = candidate.stat()
        except OSError:
            continue
        if stat.S_ISREG(st.st_mode) and st.st_size == size:
            return candidate, st.st_blocks * 512
    return None


def _gib(n: int) -> str:
    return f"{n / 2**30:.2f} GiB"


def _image_tops(tops: list[Path]) -> dict[Path, tuple[Path, int]]:
    found: dict[Path, tuple[Path, int]] = {}
    for top in tops:
        allocation = host_allocation(top) if top.is_dir() else None
        if allocation is not None:
            found[top] = allocation
    return found


def _host_allocations(tops: list[Path]) -> dict[Path, int]:
    return {image: allocated for image, allocated in _image_tops(tops).values()}


def _syncfs(descriptor: int) -> None:
    """syncfs(2) on an open directory: this file system's dirty data, and
    nobody else's. Python doesn't expose it, and only a loop-mounted image
    reaches here, so the platform is Linux by construction."""

    import ctypes

    libc = ctypes.CDLL(None, use_errno=True)
    libc.syncfs.argtypes = [ctypes.c_int]
    libc.syncfs.restype = ctypes.c_int
    ctypes.set_errno(0)
    if int(libc.syncfs(descriptor)) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))


def _sync_pruned_images(tops: list[tuple[Path, int]], prefix: str) -> int:
    """Commit each pruned image's frees before its host allocation is read
    (#3391 gate-prune-sync). Online discard happens as the journal commits,
    but a host-wide os.sync() charges the gate for every neighbour's dirty
    data too, and on a hot host that outlasted a test's whole subprocess
    budget for a target dir that wasn't even on an image. So the sync is
    scoped twice: syncfs per file system, once however many target dirs sit
    on it, and only for images something was actually removed from — the
    caller decides that last part, and it passes the device it saw before
    pruning, so a target dir replaced since can't send the sync to whatever
    file system now stands there. A file system that won't sync is named
    and left, counted in the return so the ledger doesn't dress an
    unsettled allocation up as a settled one, and a prune never fails a
    gate."""

    by_device: dict[int, list[Path]] = {}
    for top, device in tops:
        by_device.setdefault(device, []).append(top)
    failures = 0
    for device, candidates in by_device.items():
        # A target dir deleted or replaced since the prune says nothing
        # about its sibling on the same image, so each candidate gets its
        # chance to open and match; only the syncfs call itself runs once,
        # because a file system that refused it would refuse it again.
        opened: tuple[Path, int] | None = None
        problems: list[str] = []
        for top in candidates:
            try:
                descriptor = os.open(top, os.O_RDONLY | os.O_CLOEXEC | os.O_DIRECTORY)
            except OSError as exc:
                problems.append(f"{top}: {exc}")
                continue
            if os.fstat(descriptor).st_dev == device:
                opened = (top, descriptor)
                break
            os.close(descriptor)
            problems.append(f"{top}: the target dir is no longer on the image that was pruned")
        if opened is None:
            failures += 1
            print(f"{prefix}: could not sync {candidates[0]}'s image file system: "
                  + "; ".join(problems), flush=True)
            continue
        top, descriptor = opened
        try:
            _syncfs(descriptor)
        except (AttributeError, ImportError, OSError) as exc:
            failures += 1
            print(f"{prefix}: could not sync {top}'s image file system: {exc}", flush=True)
        finally:
            os.close(descriptor)
    return failures

def _settled_host_allocations(tops: list[Path], *, limit_s: float = 15.0) -> dict[Path, int]:
    """Host allocations once they stop falling. An image's online discards
    complete a few seconds after the journal commits the frees (on one slot, 4
    GiB came back within 10 s, and about half of it 0.3 s after a sync), so
    read once a second until two readings agree, for at most *limit_s*."""

    deadline = time.monotonic() + limit_s
    current = _host_allocations(tops)
    while time.monotonic() < deadline:
        time.sleep(1.0)
        latest = _host_allocations(tops)
        if latest == current:
            break
        current = latest
    return current


def _trim(prefix: str) -> int | None:
    """Run $GATE_TRIM_COMMAND, if set, to hand freed blocks back to the host
    (an image mounted without online discard keeps them until trimmed), and
    return its exit status. Its output is reported; it never fails a gate."""

    command = os.environ.get("GATE_TRIM_COMMAND", "").strip()
    if not command:
        return None
    try:
        done = subprocess.run(shlex.split(command), capture_output=True, text=True, timeout=600)
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        print(f"{prefix}: trim command failed: {exc}", flush=True)
        return -1
    for line in (done.stdout + done.stderr).splitlines():
        print(f"{prefix}: trim: {line}", flush=True)
    print(f"{prefix}: trim command exited {done.returncode}", flush=True)
    return done.returncode


def prune_targets(tops: list[Path], *, keep_hours: float = PRUNE_KEEP_HOURS, dry_run: bool = False,
                  prefix: str = "gate") -> dict[str, int | None]:
    """Prune every target dir under *tops*, print one line per top and one per
    host image behind them, and return the bytes before and after: under the
    target dirs, and allocated on the host to their images (None when they are
    not on a loop-mounted image)."""

    image_tops = _image_tops(tops)
    hosts_before = {image: allocated for image, allocated in image_tops.values()}
    # The sync's condition is the loop device, not a resolved allocation:
    # an image whose backing file this namespace can't find still has a
    # journal holding the frees, and the trim after it still wants them
    # committed (#3391 gate-prune-sync).
    loop_devices = {top: device for top in tops if top.is_dir()
                    for device in [_loop_device(top)] if device is not None}
    before_total = after_total = removed = 0
    pruned_images: list[tuple[Path, int]] = []
    for top in tops:
        if not top.is_dir():
            continue
        before = _tree_bytes(top)
        results = [prune_target_root(root, profiles, keep_hours=keep_hours, dry_run=dry_run)
                   for root, profiles in target_dirs(top).items()]
        freed = sum(r.freed for r in results)
        after = before - freed if dry_run else _tree_bytes(top)
        before_total += before
        after_total += after
        gone = sum(r.units + r.incremental for r in results)
        removed += gone
        if gone and top in loop_devices:
            pruned_images.append((top, loop_devices[top]))
        verb = "would prune" if dry_run else "pruned"
        line = (f"{prefix}: cargo target {top}: {_gib(before)} -> {_gib(after)} ({verb} "
                f"{sum(r.units for r in results)} stale unit(s) and "
                f"{sum(r.incremental for r in results)} incremental cache(s), {_gib(freed)})")
        skipped = [f"{r.root.relative_to(top) if r.root != top else '.'}: {r.skipped}" for r in results if r.skipped]
        if skipped:
            line += "; skipped " + "; ".join(skipped)
        print(line, flush=True)
    hosts_after = hosts_before
    trim_exit = None
    sync_failures = 0
    if not dry_run and removed:
        if pruned_images:
            sync_failures = _sync_pruned_images(pruned_images, prefix)
        trim_exit = _trim(prefix)
        hosts_after = _settled_host_allocations(tops) if hosts_before else {}
    for image, allocated in hosts_before.items():
        print(f"{prefix}: host allocation of {image}: {_gib(allocated)} -> "
              f"{_gib(hosts_after.get(image, allocated))}", flush=True)
    return {
        "target_bytes_before": before_total,
        "target_bytes_after": after_total,
        "host_bytes_before": sum(hosts_before.values()) if hosts_before else None,
        "host_bytes_after": sum(hosts_after.values()) if hosts_after else None,
        "trim_exit": trim_exit,
        "host_sync_failures": sync_failures,
    }


def _prune_after_gate() -> dict[str, int | None] | None:
    """Best effort: a prune failure must never change the gate's own result."""

    try:
        tops = default_prune_dirs()
        if not tops:
            return None
        return prune_targets(tops)
    except Exception as exc:
        print(f"gate: cargo target prune failed: {exc}", flush=True)
        return None


def run_prune(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="gate prune",
        description=(
            "Prune cargo build artifacts no current build can reuse: older builds of a target, "
            "and everything only they used, plus idle incremental caches. A gate prunes its own "
            "checkout's target dirs when it finishes; this command reports, and with --apply "
            "removes, by hand. Target dirs cargo is using are skipped. For target dirs on a "
            "loop-mounted image it also reports the host's allocation to that image before and "
            "after, syncing only the image file systems it removed something from so the "
            "frees commit first; with --apply, $GATE_TRIM_COMMAND (if set) runs once anything "
            "was freed."
        ),
        epilog=(
            "Examples:\n"
            "  scripts/gate.py prune                  # report for this checkout\n"
            "  scripts/gate.py prune --apply          # prune this checkout\n"
            "  scripts/gate.py prune --other-checkouts ../other/rs/target   # report for another"
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("dirs", nargs="*", type=Path,
                        help="cargo target dirs, nested ones included "
                             "(default: this checkout's rs/target and vibe-talk/target)")
    parser.add_argument("--apply", action="store_true",
                        help="remove what the report lists (default: report only, taking no locks)")
    parser.add_argument("--other-checkouts", action="store_true",
                        help="allow dirs outside this checkout, such as another slot's (refused without it)")
    parser.add_argument("--keep-hours", type=float, default=PRUNE_KEEP_HOURS,
                        help=f"keep an older build of a target built within this many hours of the newest, "
                             f"and incremental caches used within it (default {PRUNE_KEEP_HOURS:g})")
    args = parser.parse_args(argv)
    repo = Path(__file__).resolve().parent.parent
    tops = [d.resolve() for d in args.dirs] or [repo / "rs" / "target", repo / "vibe-talk" / "target"]
    outside = [d for d in tops if not d.is_relative_to(repo)]
    if outside and not args.other_checkouts:
        parser.error(f"outside this checkout ({repo}): {', '.join(map(str, outside))}; "
                     "pass --other-checkouts to include them")
    prune_targets(tops, keep_hours=args.keep_hours, dry_run=not args.apply, prefix="gate prune")
    return 0


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    parser = argparse.ArgumentParser(
        prog="gate",
        description="Gate admission: counting slots plus an exclusive class.",
        epilog=(
            "Subcommands: gate status, gate stats, gate queue [--explain] (why each "
            "queued ticket waits, and the phase-priority switch state), gate prune, "
            "gate hold [--until TIME --reason TEXT | --release] (the admission "
            "hold, #1370). "
            "Run each as `gate <name> --help`.\n\n"
            "Admission hold (#1370): `gate hold --until 2026-11-12T13:01:00Z "
            "--reason \"cpu reading\"` (or a duration such as 45m) makes every "
            "new gate wait before its preflight until the hold ends or "
            "`gate hold --release` lifts it; --no-wait-hold refuses instead "
            "(exit 79). Running gates are untouched, an expired hold is "
            "ignored, and `gate status` shows the hold. $GATE_HOLD_NOW "
            "(ISO 8601) overrides the clock for tests.\n\n"
            "Blackout windows (#907): no gate starts inside a window from the per-host "
            "config (default ~/.local/etc/agent-utils/gate.toml, override with "
            "$GATE_BLACKOUT_CONFIG or --blackout-config). Format, one or more tables:\n"
            '  [[blackout]]\n  start = "00:15"\n  end = "04:00"\n'
            '  timezone = "America/New_York"\n  reason = "neighbour nightly job"\n'
            "An end at or before the start crosses midnight. With no file there is no "
            "blackout; a malformed file refuses every start (exit 2). A start inside a "
            "window queues and starts when the window ends (--no-wait-blackout refuses "
            "with exit 78 instead, naming the next allowed start); a ticket queued "
            "before a window waits it out too. --ignore-blackout overrides a window "
            "and is recorded in the ledger. $GATE_BLACKOUT_NOW (ISO 8601) overrides "
            "the clock for tests.\n\n"
            "Disk admission (#3485): pools come from the host file "
            "~/.local/etc/host-limits/disk-pools.toml (override $DISK_POOLS_CONFIG). "
            "With no file, or no pool whose gate_roots match this gate's cwd, "
            "admission is inert and the ticket carries no disk field, although "
            "status prints one disk line and the rows carry null disk fields; a "
            "malformed file, a dangling symlink included, a backed gate pool or "
            "a missing class need refuses a fresh start by name (exit 2), and "
            "so does a need no empty pool could satisfy, before the ticket "
            "exists. The declaration is judged early and again immediately "
            "before the enqueue, so a pool rolled out during deferral or the "
            "preflight still catches the gate. The need comes from the pool's "
            "gate_classes table, whose two keys are shared (the default "
            "counting slots) and exclusive (a gate that runs alone), each a "
            "positive byte count for one gate; heavy and light are the memory "
            "floor's classes and price no disk. --disk-need-bytes may raise "
            "the class need but never lower it or stand in for a missing key. "
            "The bytes are reserved only at the "
            "grant, inside the admission lock, with same-tier tickets ahead on "
            "the same pool keeping their needs protected, so no gate leapfrogs "
            "the head for disk; a ledger that moved under a queued ticket, or a "
            "busy pool flock, pauses the grant by name instead. A gate that "
            "doesn't fit waits as disk_waiting on its ticket, and everything "
            "from the first disk refusal until another wait takes over, probes "
            "included, stays out of --wait-timeout. A nested gate whose live "
            "parent holds the reservation isn't charged again, and a bad pool "
            "edit mid-run can't kill it; every exit from the reserve landing "
            "onwards releases the row or says why it couldn't. `gate status` "
            "and `gate queue` show whether "
            "disk admission is on and what each disk-waiting ticket waits on. An "
            "older gate.py ignores the disk fields entirely: it reserves nothing "
            "and protects nobody's bytes until it drains.\n\n"
            "Deferral (#1406 gate-defer-merge-queue): no gate starts while a "
            "host-protected validation is running. Host configuration only, in "
            "~/.local/etc/agent-utils/gate-defer.toml (override $GATE_DEFER_CONFIG; "
            "the same keys in the gate-slots file are a fallback):\n"
            '  defer_unit_pattern = "protected-*"   # user units that defer a start;\n'
            '    # or a list: defer_unit_pattern = ["protected-*", "other-*"]\n'
            '  defer_unit_exclude = ["*-worker.service"]  # never defer (#1489)\n'
            '  defer_mode = "enforce"                # or "observe": log, never wait\n'
            '  defer_observe_log = "~/.local/state/agent-utils/gate-defer-observe.jsonl"\n'
            '  defer_holds_dir = "/host/path/holds"  # measurement-hold declarations\n'
            '  defer_shared_holds_dir = "~/.local/state/measurement-holds"  # shared holds (#1521; "" disables)\n'
            '  defer_quiet_command = "host-quiet"    # exit 0 means OK to run\n'
            "  owner_defers = true                   # owner priority defers too (default)\n"
            "$GATE_DEFER_UNIT_PATTERN, $GATE_DEFER_HOLDS_DIR, "
            "$GATE_DEFER_SHARED_HOLDS_DIR, $GATE_DEFER_MODE, "
            "$GATE_DEFER_OBSERVE_LOG and "
            "$GATE_DEFER_QUIET_COMMAND override per key (empty disables that "
            "signal); an empty or unset unit pattern means no unit deferral. "
            "Shared holds (#1521) live in defer_shared_holds_dir (default "
            "~/.local/state/measurement-holds): each <name>.json holds "
            '{"schema_version": 1, "marker_file": <path>, '
            '"max_hold_seconds": N, "owner": "<team>/<agent>", '
            '"reason": "...", "started_at": "<UTC ISO>"} and is in force '
            "until started_at + max_hold_seconds. $GATE_MEASUREMENT_OWNER "
            "matching a hold's owner exempts that hold for this gate. "
            "Expired holds never defer and are reported once; malformed "
            "shared holds defer (fail closed) and are re-reported hourly; "
            "a missing marker defers unless its cap already passed. While a unit matching the "
            "pattern is active (`systemctl --user list-units --no-legend "
            "'<pattern>' --state=active`), a measurement hold is in force (a "
            "`<name>.json` declaration naming `marker_file` and "
            "`max_hold_seconds`; in force from the status file's last "
            "`WINDOW-START <UTC>` until a later `WINDOW-END`, capped at "
            "max_hold_seconds — an unparseable declaration or status file counts "
            "as an active hold), or the quiet command exits non-zero, the gate "
            "waits before its preflight and again before its grant, poll-driven "
            "($GATE_DEFER_POLL_S) with no deadline, and deferral time never "
            "counts against --wait-timeout. `gate status` and `gate queue` show "
            "a deferred gate and what it waits on, and the defer mode. With "
            "defer_mode = \"observe\" (#1489) the gate never waits: each check "
            "that would have deferred appends one JSON line (UTC time, gate id, "
            "unit names / hold labels / quiet-command result) to the observe "
            "log and the gate proceeds. Units matching defer_unit_exclude "
            "never defer. A gate already running is "
            "never paused. A malformed defer file refuses a start (exit 2)."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--slots", type=int, default=int(os.environ.get("GATE_SLOTS", "2")),
                        help="concurrent shared gates (default 2, or $GATE_SLOTS); a host cap in "
                             "~/.local/etc/agent-utils/gate-slots.toml (`slots = N`, or the file "
                             "$GATE_SLOTS_CONFIG names) lowers it and is re-read on every poll")
    parser.add_argument("--exclusive", dest="cls", action="store_const", const="exclusive", default="shared",
                        help="run alone: wait for an empty box and block new admissions")
    parser.add_argument("--wait-timeout", type=float, default=0.0, help="give up queueing after N seconds (0 = wait forever; deferral, memory-floor and disk-admission waits don't count); also bounds the wait for an admission hold to lift")
    parser.add_argument("--no-wait-hold", action="store_true",
                        help="refuse a start while an admission hold is active (exit 79, naming its reason and end time) instead of waiting before the preflight for it to lift (#1370; see `gate hold --help`)")
    parser.add_argument("--blackout-config", default=None,
                        help="blackout config path (default $GATE_BLACKOUT_CONFIG or ~/.local/etc/agent-utils/gate.toml)")
    parser.add_argument("--ignore-blackout", action="store_true",
                        help="start even inside a blackout window; the override is recorded in the ledger")
    parser.add_argument("--no-wait-blackout", action="store_true",
                        help="refuse a start inside a blackout window (exit 78) instead of queueing until it ends")
    parser.add_argument("--rerun", action="store_true",
                        help=f"a short solo rerun of at most {RERUN_MAX_STEPS} already-run steps named with "
                             "--selected: runs in the shared class unless a selected step is declared "
                             "timing-sensitive in the DAG (gate-exclusive) or unknown (#1260); "
                             "sorts ahead of every ordinary queued ticket "
                             "(FIFO among reruns); it still waits for running gates. "
                             "Example: gate.py --rerun -- common/bin/dagrun run --dag validation.dag.yaml "
                             "--keep-going --selected vibe-talk.check.fold-latency-browser")
    parser.add_argument("--rescues", default=None, metavar="RUN_ID",
                        help="the gate run this rerun rescues, recorded in the request "
                             "spool so a rerun receipt can name its gate (#3145)")
    parser.add_argument("--slice", default=None, metavar="NAME",
                        help="run the gate's systemd scope under slice NAME (systemd-run --slice); "
                             "absent keeps the scope directly under the user slice")
    parser.add_argument("--priority", choices=["normal", "owner"], default=None,
                        help="queue priority (default $GATE_PRIORITY, else normal). `owner` "
                             "fast-tracks work the owner asked for (#1180): the ticket is "
                             "admitted ahead of every queued ticket, reruns included (FIFO "
                             "among owner tickets), and never preempts a running gate or a "
                             "gate already in its exclusive phase. Requires --priority-reason "
                             "(or $GATE_PRIORITY_REASON). Example: GATE_PRIORITY=owner "
                             "GATE_PRIORITY_REASON='#286 owner UI fast-track' scripts/gate.py "
                             "-- python3 scripts/validate.py --all --keep-going")
    parser.add_argument("--priority-reason", default=None,
                        help="why this run is owner priority, such as the issue number or the "
                             "owner's request (default $GATE_PRIORITY_REASON); recorded in the "
                             "ticket, history and ledger and printed by `gate status` and "
                             "`gate queue`. Required with --priority owner; ignored otherwise")
    parser.add_argument("--no-local-preflight", default=None, metavar="REASON",
                        help="queue a full gate without a fresh local validate pass for this tree "
                             "(#1262 gate-local-preflight); REASON is required and recorded in the "
                             "ledger. Without it, a full gate needs a recorded local "
                             "`validate.py --base github/main` pass for the same tree within 24h")
    parser.add_argument("--skip-preflight", action="store_true",
                        help="queue without the preflight. Before queueing, a top-level run checks "
                             "this checkout with the validation steps " + " and ".join(PREFLIGHT_STEPS)
                             + " (no consuming-project names; standalone package docs and complete "
                             "test censuses), ~20 s, and refuses to queue (exit "
                             f"{PREFLIGHT_EXIT}) if either fails, printing the failing lines. A nested "
                             "gate and --rerun skip it. The skip is recorded in the ledger")
    parser.add_argument("--memory-class", choices=["heavy", "light"], default=None,
                        help="memory-floor job class (#2062; default $GATE_MEMORY_CLASS, else "
                             "heavy, or light for a --rerun --selected single step; --exclusive "
                             "is always heavy). Admission: MemAvailable - need >= the host floor "
                             "in ~/.local/etc/host-limits/memory-floor.toml")
    parser.add_argument("--memory-need-gib", type=float, default=None,
                        help="this job's memory need in GiB for the floor (#2062; default "
                             "$GATE_MEMORY_NEED_GIB, then $GATE_MEMORY_MAX_GIB, then the ledger's "
                             "measured peak, then 32 GiB heavy / 8 GiB light)")
    parser.add_argument("--disk-need-bytes", type=int, default=None, metavar="BYTES",
                        help="this gate's disk need in bytes (#3485): it may raise the pool's "
                             "gate_classes need for this gate's class but never lower it below "
                             "that class floor. Pools come from $DISK_POOLS_CONFIG or "
                             "~/.local/etc/host-limits/disk-pools.toml; with no file, or no pool "
                             "matching this cwd, the gate says so and reserves nothing")
    parser.add_argument("--ledger", default=None,
                        help="durable ledger path (default ~/.local/state/agent-utils/gate-ledger.jsonl, or $GATE_LEDGER); the admitted command also gets $DAGRUN_PROFILE_DIR=profiles/ beside it unless the caller already chose a store or --no-profile, and a pruned run's journal is gzipped to gate-journals/ beside the gate-log root ($GATE_JOURNAL_ROOT) before its logs go")
    parser.add_argument("--allow-slot-root", action="store_true",
                        help="run a full gate from a checkout hosting nested worktrees (#2044); "
                             "without it that slot root is refused, because its own branch "
                             "may be stale. The head and branch print either way")
    parser.add_argument("--no-prune", action="store_true",
                        help="skip the cargo target prune a finished run does (also $GATE_PRUNE_TARGETS=off; "
                             "see `gate prune --help`)")
    if argv[:1] == ["hold"]:
        return run_hold(argv[1:])
    if argv[:1] == ["admission-dir"]:
        return run_admission_dir(argv[1:])
    if argv[:1] == ["status"]:
        return show_status(parser.parse_args([]))
    if argv[:1] == ["queue"]:
        queue_parser = argparse.ArgumentParser(
            prog="gate queue",
            description=(
                "List running runs and queued tickets in grant order (owner tier, "
                "then rerun tier, then FIFO; #1180), except that after N "
                "consecutive owner admissions the oldest non-owner ticket is "
                "next (#1219 interleave; N is $GATE_INTERLEAVE_AFTER or "
                "`after_owners = N` in $GATE_INTERLEAVE_CONFIG or "
                "~/.local/etc/agent-utils/gate-interleave.toml, default 2). "
                "Each line shows position, class, priority, age and cwd, and a "
                "warning names the oldest normal wait over 2h. The header "
                "shows the phase-priority switch (#1146): on/off and what decided "
                "it ($GATE_PHASE_PRIORITY=1/0, else `phase_priority = true` in the "
                "per-host file $GATE_PHASE_PRIORITY_CONFIG or "
                "~/.local/etc/agent-utils/gate-phase-priority.toml; default off). "
                "The header also shows whether disk admission is on (#3485), "
                "and a ticket a pool matched shows its pool, need and current "
                "disk blockers. An older gate.py reads the same tickets: it "
                "sorts by the same `rerun` field and ignores the phase and "
                "disk fields."),
            epilog=(
                "Examples:\n"
                "  scripts/gate.py queue             # grant order, marks and ages\n"
                "  scripts/gate.py queue --explain   # why each ticket waits"),
            formatter_class=argparse.RawDescriptionHelpFormatter,
        )
        queue_parser.add_argument("--explain", action="store_true",
                                  help="for each queued ticket, name what blocks it: the running "
                                       "runs it waits for, the tickets ahead of it and why each is "
                                       "ahead (owner tier, rerun tier, or FIFO), a full shared box, "
                                       "disk admission the class rules already admit it past "
                                       "(#3485), or an active blackout; an unmarked exclusive-phase ticket also gets a "
                                       "starvation line counting reruns queued after it that stand "
                                       "ahead of it")
        queue_parser.add_argument("--slots", type=int,
                                  default=int(os.environ.get("GATE_SLOTS", "2")),
                                  help="concurrent shared gates for the full-box check "
                                       "(default 2, or $GATE_SLOTS); a host cap lowers it")
        queue_parser.add_argument("--blackout-config", default=None,
                                  help="blackout config path (default $GATE_BLACKOUT_CONFIG or "
                                       "~/.local/etc/agent-utils/gate.toml)")
        return show_queue(queue_parser.parse_args(argv[1:]))
    if argv[:1] == ["prune"]:
        return run_prune(argv[1:])
    if argv[:1] == ["stats"]:
        stats_parser = argparse.ArgumentParser(prog="gate stats")
        stats_parser.add_argument("--since", default=None,
                                  help="window: Nh, Nd, or an ISO date/time (default all time)")
        stats_parser.add_argument("--ledger", default=None, help="ledger path (see --ledger)")
        return show_stats(stats_parser.parse_args(argv[1:]))
    if "--" in argv:
        cut = argv.index("--")
        args = parser.parse_args(argv[:cut])
        command = argv[cut + 1:]
    else:
        # No explicit command: gate flags are consumed here, the rest belong
        # to validate.py (the drop-in replacement for the flock line).
        args, rest = parser.parse_known_args(argv)
        command = [sys.executable, str(Path(__file__).with_name("validate.py")), *rest]
    if not command:
        parser.error("no command to run")
    global _CHILD_REGISTRIES_FAILED
    _CHILD_REGISTRIES_FAILED = True

    def _on_term(signum: int, _frame: object) -> None:
        _cleanup_child_registries()
        raise SystemExit(128 + signum)

    _previous_term: object = None
    try:
        _previous_term = signal.signal(signal.SIGTERM, _on_term)
    except (ValueError, OSError):
        pass  # Not the main thread: the finally below still applies.
    try:
        exit_code = run_admitted(args, command)
        _CHILD_REGISTRIES_FAILED = exit_code != 0
        return exit_code
    finally:
        _cleanup_child_registries()
        if _previous_term is not None:
            try:
                signal.signal(signal.SIGTERM, _previous_term)  # type: ignore[arg-type]
            except (ValueError, OSError):
                pass


if __name__ == "__main__":
    raise SystemExit(main())
