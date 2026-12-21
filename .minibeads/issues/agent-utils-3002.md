---
title: 'orphan-reaper-latency: one reaping pass reaps every adoptee behind a leader zombie, not one adoptee per /proc scan'
status: open
priority: 1
issue_type: bug
labels:
- gate
- dagrun
- validation
created_at: 2026-12-11T23:20:00-08:00
updated_at: 2026-12-11T23:20:00-08:00
---

# Description

#2759 test-orphan-signal-guard gave the test runners orphan custody, but its reaper collects a batch of adoptee zombies far too slowly, and one copy can leave them unreaped indefinitely.

`waitid(WNOWAIT)` reports one exited child and, while that zombie stays, reports that same zombie again. Peeking alone can therefore neither enumerate exited children nor skip past a leader or helper zombie whose own waiter has not run. dagrun's editions (`py/dagrun/orphan_custody.py`, `rs/dagrun/src/orphan_custody.rs`) answer a blocked peek with a `/proc` scan -- list every process, read every `stat` -- and then reaped exactly one adoptee from that snapshot, returned, peeked the same leader, and scanned everything again. A batch of N adoptees behind one leader zombie cost N full scans. `scripts/orphan_custody.py` had no scan fallback at all: a leader zombie ahead of adoptees starved their reaping until the leader's waiter ran, however long load descheduled it.

A zombie still answers `kill(pid, 0)` as alive, so under gate load the probes waiting for a process to be gone time out on zombies custody was going to reap eventually. That is the waiver family seen in gate runs `1797024300082804991-c914a8b2`, `1797040513754411434-829f87e5`, `1797043109767386753-50e429a4` and `1797055473998016163-8fae29a6` (agentctl client cases three times, and a dagrun profile case), and a warm-spare zombie of the same shape in a chat-session lane. The caller cadence makes the old loop worse than slow: the reaper thread sleeps 5 ms only when a pass reaped nothing, so while a non-adoptee zombie lingers with no adoptees behind it, a full scan repeated at the poll cadence -- one core reading `/proc`, competing with the very waiter that would unblock the peek.

# Design

One pass reaps every adoptee it can see, identically in all three copies:

- Drain the peek first. Reaping the adoptee `WNOWAIT` reports is the only way to make the next peek move on, so a pass keeps peeking while the peek yields adoptees. A peeked adoptee whose `waitpid` fails (gone already, or interrupted) ends the pass: the peek would only report that same zombie again, and the caller's poll is the retry.
- When the peek blocks on a non-adoptee, take one `/proc` snapshot and reap every positively identified adoptee in it -- never the blocker, a leader, a helper, a pending step's child, or a child whose cgroup is unknown. Positive identification is exactly #2759's: step cgroup plus leader exclusion in dagrun, leader exclusion (and any supplied check) in the scripts runners, which gain the snapshot fallback they lacked. Adoptees that exit after the snapshot are the next pass's work.
- Pace scans, not peeks. A pass that scanned does not scan again until 50 ms have elapsed; adoptees the peek itself yields are still reaped at the 5 ms poll cadence. The pause is short against the seconds a probe waits for a zombie to be gone, and it frees the core for the waiter that unblocks the peek. A bounded drain needs no exemption and runs no scan of its own (cold review of the first cut caught dagrun's teardown probing `/proc` outside the lock and pause, once per draining step per poll): the pass reports the shared scan -- when it began and which identified adoptees its `waitpid`s failed -- and a drain stops on a snapshot that began at or after its start (advanced when it learns of work that snapshot cannot have answered) and left none of its adoptees unreaped, whoever took it. Concurrent drains behind one blocker share one paced scan; a drain the pause makes wait polls until some pass scans. The pause is armed only after the snapshot's reaping, so a reap phase longer than the pause licenses no immediate rescan, and `scripts/orphan_custody.py` -- whose drain never probed -- gets that arming too. At most one scan per pause interval is then true process-wide.
- The Python predicate copies entry fields under the registry lock, as the Rust edition clones its entries (same cold review): registration does not take the reap lock, so reading mutable entries let a leader registering between the leader check and the cgroup check be absent from the first and present, no longer pending, for the second -- a fast-exiting leader reaped as an adoptee. The scripts predicate already checks leader and leader-expected atomically under its lock.
- Serialize whole passes with one lock. The reaper thread and a step thread draining at teardown both run passes; interleaved between a snapshot and its waitpids, each could claim the other's zombies. Registration never takes the lock, so a pass can still read the registry.
- No start-time identity recheck, deliberately. A snapshotted zombie's pid cannot be reused under the pass: the zombie pins it until its parent reaps it, this process is that parent, the only waiters for adoptees are the serialized passes, and every other waiter waits for its own exact pid, which positive identification excludes. `waitpid` is by exact pid regardless, so a candidate already gone answers `ECHILD` and is skipped without abandoning the rest of the snapshot. A start-time recheck would only shrink a window the pinned zombie already closes; custody recorded no start ticks before, and none are added.
- Not chosen: enumerating children from `/proc/self/task/*/children`. It needs `CONFIG_PROC_CHILDREN`, which is absent where this was measured (no task children file at all), so the full scan would remain as the real path there and the cheap path would go unexercised where it matters. Not chosen: bounding the scan by dropping candidates -- the snapshot is already only this process's zombie children.

`proc_scans` counts snapshots beside the existing `reaped_adoptees` diagnostic, so the regression tests assert the scan count itself rather than a duration.

# Acceptance Criteria

- A leader zombie ahead of N adoptee zombies: one pass reaps all N and takes exactly one `/proc` scan, in the Python edition, the Rust edition, and `scripts/orphan_custody.py`. Leaders, a helper outside every step cgroup, and an unknown-cgroup child in the same snapshot stay zombies, and their exit statuses are still their own waiters' to take, intact.
- No adoptees behind a lingering leader: passes inside the scan pause never scan, and the first pass after it scans exactly once.
- The peek path is unpaced: one pass drains every adoptee the peek yields and scans not at all; a peeked adoptee already gone ends the pass instead of spinning.
- A snapshot candidate already gone (`ECHILD`) does not abandon the rest of the snapshot.
- Concurrent teardown drains behind one blocker cost one paced scan between them and none while paused, in both dagrun editions; a drain beginning after a scan does not stop on it, and a failed adoptee `waitpid` is retried by a later paced scan rather than read as clean. A leader registering mid-predicate is never an adoptee, pinned by a deterministic interleaving case; a reap phase longer than the pause licenses no immediate rescan.
- Real-process fixtures, event-based: waits observe `/proc` state, deadlines only bound failure, and no assertion is a wall-clock budget. Custody has no cross-language differential case (the differential exercises the unboxed core, where custody never activates); the editions are held to the same pass by mirrored cases and the existing boxed end-to-end cases.

# Notes

Filed 2026-12-11 from the gate waiver family above. The number was checked free against main at 3472b42dc, which carries #3000 and #3001 and no #3002 issue.

#2759 test-orphan-signal-guard assessment, same lane: its code landed in `5c867bb75` (custody in the shard supervisor, the component runner, gate.py and both dagrun editions; `scripts/check_signal_targets.py` with its two hygiene steps and allowlist), and that commit records the dynamic cases passing, boxed dagrun in both editions included. Left open rather than closed here: its acceptance also asks for a cold review before the gate, and no review record for it exists in the tree, so that item is unproven from the repository; and "each runner reaps adopted orphans while it runs" is only fully true of the scripts runners once this issue's snapshot fallback lands. Whoever holds the review evidence can close it with that named.

Landed, but not closed here (2026-12-18). Both commits are ancestors
of origin/main: 92e49e2efb (one pass reaps every adoptee behind a
leader, in all three copies) and 74fec115ed (teardown drains share the
paced scan, and a registering leader is never an adoptee). Each commit
names its focused real-process tests and says explicitly "no gate", so
there's still no named gate evidence in the tree. Whoever runs or holds
that gate should name the ticket here and close the issue; the #2759
cold-review record above is still missing on its own terms.
