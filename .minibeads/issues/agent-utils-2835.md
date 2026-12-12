---
title: 'wrkslots-writer-holds: warm the event cache before the locks and move fleet mount probing out of write-handoff and release'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
- lock-scope
created_at: 2026-12-05T17:35:00+00:00
updated_at: 2026-12-12T14:52:00+00:00
---

# Description

[rhino-preview] `write-handoff` and `release` still have the pre-#1276 adopt shape. Each command is a fresh process with an empty event memo. Inside the exclusive global and machine locks, each one runs the whole-fleet validation: `_cmd_write_handoff` calls `_validate_global_state(config, require_repository=False)` under `_mutation_locks`, and `_cmd_release` calls `_validate_global_state(config)` the same way. On a cold memo that validation reads, parses, and chain-verifies every event file of every machine while holding the locks.

#1276 measured this shape on a disposable copy of a measured registry with 79,044 event files and 193 active rows: adopt held the exclusive lock for 16.6-28.8 s and read 79,051 event files under it. Converted, adopt held 1.2-3.5 s and read 2. #1276 lists `_cmd_release` and `_cmd_write_handoff` as not converted.

On 2026-12-05 about 200 lanes ran `write-handoff` at once on a shared host. The serialized writer holds starved a `create`, which was refused after its full 900 s writer wait with nothing created. Each handoff pays the full cold parse under the lock, so the queue drains at one full parse per writer.

The same locked sections also probe dead FUSE mounts fleet-wide. `_discover_dead_mounts` starts one bounded child process per `fuse*` mount point inside any slot root or recorded checkout. A wedged mount costs its full 5 s probe bound inside the hold, although only the acted slot's mounts can refuse the command. Other slots' findings are warnings.

Related work, separate from this issue: #2833 makes reader admission writer-fair. This issue shortens the writer holds themselves. The two compose: shorter holds drain faster under fair admission, and the warming pass below takes no lock, so admission changes cannot delay it.

# Design

Two changes land together, for `write-handoff` and `release` only. No persisted field, file, or schema changes. The locked validation still decides every outcome, byte for byte as today.

**P1: lock-free warming.** Before `_mutation_locks`, each command runs the same fleet validation once through `_validate_global_state_once`, with the same `require_repository` flag as its locked call (`False` for write-handoff, `True` for release), because the replay memo key includes that flag. Failures are swallowed: the locked validation repeats the work and reports the failure. The plain `_validate_global_state` is never used for warming, because on an active/archive overlap it takes a shared registry lock for up to 60 s. The `_once` form takes no lock at all, so warming completes while another writer holds the exclusive locks.

The event memo already makes this safe. A memo entry is trusted only when the file identity (device, inode, size, mtime, ctime), sequence, and previous digest all match, and only for files stable for 2 s before they were observed. Event files are append-only, and every atomic replace brings a new inode. Readers have relied on the same warming pattern since #1172. After warming, the locked validation stats settled files instead of parsing them. Files appended by this command itself still parse under the lock, as they must.

Warming moves parse cost from serial to parallel: every queued writer now parses at once, where the exclusive lock used to throttle parsing to one process at a time. The mutation memo has no byte cap, so each warmed process keeps its parsed history. Landing therefore requires the memory measurement in the acceptance criteria. If the measured product of one warmed process's peak resident size times the expected herd size could exceed the host memory floor, this change also adds a bounded, event-based wait before warming (a flock permit set, so waiters wake on release), with a named outcome: on expiry the warming is skipped with a printed note and the command proceeds cold, exactly as today. A command is never refused for memory.

**P2: fleet mount probing leaves the lock.** Dead-mount discovery gains a probe scope. Fleet discovery runs lock-free, on the states the warming validation returned, and only records findings. Under the locks, only mount points inside or holding the acted slot are probed, because those are the only points that can refuse. The locked findings loop is unchanged: it re-judges ownership from the locked states, refuses the acted slot's dead entry, and prints one warning per other entry. The default scope stays fleet-wide, so every other caller keeps today's behaviour.

One freshness rule: acted-scope probing re-probes acted-scope points even when the lock-free pass already recorded them. A mount that answers live under the lock is removed from the findings before the loop. A mount can recover while this command queues, and refusing on the stale lock-free finding would be a false refusal. The cost is at most one bounded probe per acted-scope point. A mount in another slot that dies after the lock-free pass may miss its warning in this command; other slots' findings are point-in-time warnings today as well.

What stays under the lock in this change, deliberately: release's fleet storage scan (`_assert_command_registry_storage`), write-handoff's foreign-checkout and target-storage Git probes, the local chain walks, and the fsyncs. This issue removes the fleet parse and the fleet probing, not every locked cost.

# Acceptance Criteria

- Counted, never timed: during `write-handoff` and `release` on a settled registry, zero pre-existing settled event files are parsed while the exclusive lock is held. Files the command itself appends may parse. The pre-lock warming parses cover every settled file. These tests fail on the parent, where every settled parse happens under the lock (`py/wrkslots/tests/test_writer_lock_scope.py`).
- The warming pass completes while another writer holds the exclusive global and machine locks, proven by the parse counter reaching the settled count before the test releases its locks. The test fails on the parent, where the command queues on the lock before parsing anything.
- Dead-mount probes under the lock cover only acted-scope points for both commands. Another slot's dead entry is probed before the lock, warned about once, and does not refuse. A wedged mount in another slot never starts a probe under the lock. These tests fail on the parent, where fleet probing runs under the lock.
- The acted slot's dead entry still refuses both commands, writing nothing. An acted-scope mount that recovers between the lock-free pass and the locked probe does not refuse.
- A corrupt registry still refuses from the locked validation after the swallowed warming failure, with the same refusal and nothing written. A writer that commits during warming is seen by the locked validation: a hold committed by the warming hook makes `release` refuse the held slot.
- The warming uses the locked call's `require_repository` flag: with another slot's repository path missing, `write-handoff` succeeds with zero settled parses under the lock, and `release` refuses.
- Memory measurement before landing, on a disposable registry copy or a synthetic registry at the named event count, never on a real registry: record the event count, one warmed process's peak resident size, the cold baseline, the herd size (200 by default), and the product against the named memory floor. Ship the bounded warming wait only if the product plus reserve could exceed the floor.
- No new persisted field, file shape, or event payload change: an older pinned reader sees exactly the files it sees today.
- The existing dead-mount, event-memo, heartbeat and transfer lock-scope, prevalidated-mutation, lifecycle handoff and release, and Rust differential suites pass. Every new test file is classified in `validation/components.json`.

# Notes

Follow-up issues this change deliberately does not cover:

- The nine other writers with the same validate-under-lock shape (register, import-existing, supersede-handoff, recover-unbound-owner, capture-drafts, hold, unhold, adopt-checkout, finish) get the same warming call in one follow-up. The helper makes each conversion small; they are low-frequency coordinator operations, not the measured herd.
- The Rust edition has the same lock-then-validate shape in its handoff and release writers, and its chain loader has no identity-keyed cache. Mirroring P1 there needs a chain cache first. The Rust dead-mount report also runs its census under the locks. Both belong to a Rust follow-up.
- Release's fleet storage scan under the lock (the reading's P2b): its warnings print after owner authorisation today, so moving it needs the capture-and-replay handling heartbeat already has.
- The adopt commit and the heartbeat and transfer-owner locked fallbacks still probe mounts fleet-wide under the lock. Their lock-free rounds already discover fleet findings, so the acted-scope split applies there too, in the same follow-up family.
- Extending the prevalidated tolerate classifier to other slots' handoff events, and converting write-handoff and release to fully prevalidated mutations, stay separate follow-ups. Under a handoff herd the converted shape without the classifier change takes the locks more often, not less.

The memo's files cache clears at 131,072 entries. If a registry's event count exceeds that, warming is partly wasted; the measurement records the count against the limit.

### 2026-12-12 memory measurement: herd exceeds the floor; permit decision needed

[muse] Rebased onto current `origin/main` (`a0dd2fb55`). The one
write-handoff conflict is resolved with the warming calls after main's
relay if/else, so relayed handoffs warm too. `_discover_dead_mounts` is
now inside `_prewarm_dead_mount_discovery`'s try. Accepted warnings
gap: if warming fails, the slot is absent from the warmed states, or
discovery fails, fleet discovery never (or only partly) runs, so that
command may drop other slots' dead-mount warnings. Safety is intact --
the locked report always probes the acted slot -- and a fleet-scope
fallback under the lock would restore the wedged-probe hold this issue
removes.

Measurement (synthetic only, no real registry or log; fixture deleted
afterwards). A real three-slot fixture (16 events, 31,835 bytes) was
extended with valid hash-chained `active-state-recorded` events of
exactly 27,000 bytes each (the #2705
wrkslots-events-replay-cost-and-compaction mean: 103,842 files, about
2.8 GB; 103,842 x 27,000 = 2.804 GB), indent-2 JSON as written in
production, each carrying the real active record plus 13
record-shaped evidence rows with unique slots, branches and heads and
a roughly 439-byte note. Structured record shape, not one long string,
because #2705 attributes the size to later state events. Each arm was
a fresh clean-environment process that entered an event-memo scope,
advanced the memo clock past the stability window, ran
`_prewarm_writer_registry(require_repository=False)` and a second
`_validate_global_state_once` (the locked-validation reuse shape),
held the memo, and reported `ru_maxrss`:

- cold (import and config, no warming): 33,972 KiB; base fixture
  warmed: 33,956 KiB.
- 10,000 synthetic events (10,016 total, 270,031,835 event bytes):
  577,484 and 580,044 KiB (mean 578,764 KiB).
- 25,000 synthetic events (25,016 total, 675,031,835 event bytes):
  1,399,100 and 1,399,092 KiB (mean 1,399,096 KiB).
- Slope 54.6888 KiB per 27,000-byte event, intercept 31,876 KiB.
  Extrapolated to 103,842 events: 5,710,870 KiB = 5.446 GiB for one
  warmed process; herd 200 = 1,089.262 GiB.
- `scripts/memory_floor.py check --class heavy --need-gib 1089.262`
  (defaults, no host floor file): MemTotal 1,010.415 GiB, heavy floor
  101.041 GiB, MemAvailable 838.163 GiB at the check, margin
  -352.140 GiB, `never_admissible: true`, exit 78. The product
  exceeds MemTotal minus the floor (909.374 GiB, about 167 such
  processes) and MemTotal itself, so this is not a reserve-size
  quibble. At the check, MemAvailable minus the floor admitted about
  135.
- Count against the memo limit: 103,842 is 27,230 below the 131,072
  files-cache limit, and still growing when #2705 measured it.

Caveats: full RSS per process (shared pages counted each time; the
whole cold baseline is only about 6.5 GiB across 200, so sharing
cannot change the verdict). The production payload mix is unknown --
a long-string-heavy log would parse smaller than this record-shaped
one, while a real registry's active, archive and path-check derived
state is larger than this three-slot fixture's. A disposable copy
could resolve the mix; no real log was read here.

Therefore, by this issue's own criterion, the bounded warming wait is
needed before landing, and no permit code was written in this pass:
the permit count and wait bound are a coordinator decision (sizing
input above: about 5.446 GiB per warmed process at 103,842 events,
growing about 54.7 KiB per event), the permit locks need their own
subdirectory, and the named outcome stays skip-warming-with-a-note on
expiry, never refuse. Not landable until that decision is made or a
disposable-copy measurement overturns the synthetic one.

### 2026-12-12 permit decision, implemented

[muse] The bounded warming wait ships with this change. A
write-handoff or release takes one empty flock file in
`<control>/warming-permits/` (its own subdirectory; no registry
identity inventories it, the slot-root scans in both editions skip
it as wrkslots storage -- in the nested layout the control directory
is the worktrees directory, so without that exclusion every
unscoped `recover` refused it as a directory without a row and
scoped commands warned about it -- and only the flock on an
open descriptor counts) before warming, and keeps it in the event
memo until the memo is dropped -- releasing it at the end of warming
would let the herd warm in turns and then queue warmed, bounding
nothing. Nothing inside a registry or configuration lock section
waits for a permit (the two register apart, so the guard asks both),
and a command carrying a coordinator config-lock claim tries one without
waiting, so holders queueing for the mutation locks cannot deadlock.

The wait is event-based, never polled: a free permit is taken
non-blocking, otherwise one helper thread blocks in the kernel on
each permit and the waiter wakes on the first release of any of
them; a cancelled helper unlocks and closes its own descriptor when
the kernel grants it; cancellation runs in a `finally` under the
decision lock, so a helper the herd's thread pressure will not start
degrades to cold instead of crashing the command, and an interruption
leaves no helper to win and hold a permit afterwards. The bound is the
command's own `--wait-lock` (so an explicit zero tries once), capped
at a named 900 s. On expiry, or when the permits are unusable,
warming is skipped with a printed `NOTE:` and the command proceeds cold exactly as before
warming -- never refused for memory, at the accepted cost of that
command's other-slot mount warnings.

The count is derived from MemTotal, not MemAvailable, which moves
with the herd itself. It is not a fixed set: census growth, a
transient census or floor failure, and the over-bound drop to one all
change the index range while high permits are held, and append-only
growth bounds the overshoot to roughly the previous count. The budget
is what MemTotal leaves after a named 75% host reserve and after the
#2062 heavy floor read from that contract's per-host file
(`$MEMORY_FLOOR_CONFIG` or
`~/.local/etc/host-limits/memory-floor.toml`, the meminfo override
honoured too; defaults -- at least 64 GiB and 10% of MemTotal -- only
for an absent file or key, a malformed file failing closed to one
permit), whichever leaves less, less one warmed process for the
writer that may parse cold under the locks; the count clamps to at
least one and at a named cap of 16. That minimum is a decision, stated
plainly: it deliberately admits one warmed writer beside the one cold
writer even when the budget is zero or the census is over-bound, a
bounded doubling on small hosts, because zero permits would disable
warming outright on every host below the heavy floor, tiny registries
included. One process is estimated from a cheap lock-free census (one
listing and one lstat per file the validation may parse, no content,
bounded at 262,144 events and 16 GiB): the measurement's 31,876 KiB
intercept plus the larger of 54.6888 KiB per event and that charge
scaled by event bytes at the measured 27,000-byte event, plus snapshot
bytes added at the same byte rate -- the unbounded `ACTIVE`/`ARCHIVED`
JSON of a machine with no events (a legacy multi-GiB archive is not
estimated near the intercept) and a `SNAPSHOT` fold the loader would
actually read. So 103,842 measured-size events estimate 5.446 GiB, a
smaller registry warms more writers and a fatter one fewer. An
unreadable MemTotal or floor, a census the strict loader would
refuse, or a census past its bounds warms one writer at a time rather
than guessing. At the measured registry: 16 permits (the cap) on the
measured 1,010.415 GiB host, 10 on 256 GiB, 4 on 128 GiB, 1 at or
below the floor. Caveats kept: permits are per control directory, so
two registries budget separately, the other lock-free validators (the
prevalidated mutations) are not bounded by this change, and at the
default 30 s wait most of a 200-writer herd expires together and
queues cold, so one cold writer can still take the long locked parse
-- throughput, not safety.
