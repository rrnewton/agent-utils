---
title: 'wrkslots-fenced-finish-strands-seal-on-busy-state-lock: a fenced validate finish refuses on a busy state lock and strands the batch seal'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-11-23T05:45:00-05:00
updated_at: 2026-11-28T21:12:20-05:00
---

# Description

A fenced `wrkslots remove --validate-complete` that finds the worktrees ACTIVE state lock busy REFUSES after the fence: the revalidate step refuses, the rollback needs the same lock and refuses too, and the caller exits. The interrupted validate-batch seal is kept while the finish journal is outstanding, so it blocks every validate admission and every create-journal classification on the host until a coordinator runs recover. A consuming team saw this four times in 24 hours; the lock holder can be any long wrkslots command (an audit, or anything else holding the state lock).

# Design

- After the fence, a finish must complete or roll back, never just exit: wait for the revalidate/rollback lock, bounded (about 600 s), while holding the writer-intent turnstile so new writers queue behind it, instead of refusing. Only when the bound expires refuse, leaving the journal for recover with a clear message.
- Waiting for a lock is not work under a lock; keep the work done once the lock is held constant-time (owner rule).
- One overall lock deadline for a whole remove (added by the coordinator from the same consumer report): `--wait-lock` used to apply per lock take, and a teardown remove takes the locks at least four times, so its worst case was about four times the wait plus census plus deletion. Every pre-fence take of one remove now waits only what remains of a single overall deadline, and a take that finds it spent refuses with a named reason (the lock, the waited time, the phase). After the fence, the bounded finish wait above governs instead, so a spent pre-fence budget can never strand a seal.
- Second part: shorten the audit's lock hold: snapshot under the lock, validate the event chain outside it, and re-check with an O(1) generation compare.

# Acceptance Criteria

- Test: a fenced finish meets a held state lock that is released within the bound -> the finish completes; held past the bound -> a clear refusal with the journal kept for recover; in neither case is a seal left without its finish journal.
- Test: a remove whose lock takes are counted shows at least four takes sharing the one overall deadline, and a take that finds the deadline spent refuses naming the lock, the waited time and the phase. No test decides pass/fail on wall-clock time.
- The audit's measured lock hold on a large registry drops, with the before and after numbers recorded.

# Notes

Reported by a consuming team (P1); filed by the coordinator. Owner: the lane working on #2125 (history read outside the config lock), as its next commit.

Scope notes from the commit-1 cold review: the deferred completion
of ordinary (agent) removals waits the same fenced bound after its
fence, although no seal is involved there -- after a deletion, a
short wait would strand the same way. The lock-wait budget counts
only time actually blocked on the locks, not elapsed wall time.
One existing lock-scope test
(`test_grouped_member_paused_in_group_scan_refuses_child_recover`)
never reaches its group scan on this host: the pre-group census
scans measured 77-101 s each, past its timeouts. It fails
identically on clean main, so it is the wall-bound census family
(#2499), not this change.
The Rust edition's ordinary completion still waits `--wait-lock`
and it has no shared remove budget; that divergence is recorded
here for the edition cutover.

## Resolution

Commit 1 landed on main as 3aa4349b..82be50d2 (tip 82be50d2):
after the path fence, a validate finish waits a bounded 600 s for
the state lock (holding writer intent) to revalidate, roll back or
record completion, and refuses only at the bound with its finish
journal and batch seal kept for recover; the grouped path matches
the serial shape; the seal-retire take waits its own bound; and
every pre-fence lock take of a remove shares one budget counting
only blocked time. Part 2 (the audit's lock hold) remains open as
its own commit.
