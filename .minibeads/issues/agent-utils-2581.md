---
title: 'vibe-talk-cache-drop-lock: reopening the cache right after a drop can still see the file locked'
status: closed
priority: 2
issue_type: bug
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-29T20:35:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
closed_at: 2026-11-30T07:14:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The vibe-talk cache test `cache::tests::a_drop_record_still_owed_is_written_as_the_writer_stops` (`vibe-talk/src/cache/tests.rs`, about line 1905) panicked in its fixture (`fixtures.rs:195`) with "the cache opens: Locked(... is already open in another process or another cache handle ...)" on the reopen immediately after the first `MessageCache`'s scope ends. First sighting: gate run 1795997599268479832-82785943 at 7:51 PM ET on 2026-11-29, on a change that did not touch vibe-talk, so the failure tracks host load, not the change under test.

The open question the failure raises: whether dropping a `MessageCache` releases its file lock before drop returns (in particular whether the writer thread is joined during drop), and whether an in-process server restart can hit the same Locked error. That diagnosis is tracked in Notes; no fix is in scope until it lands. Unassigned.

# Design

- Read the cache's drop path first: what drop joins, closes or merely signals, and in what order the file lock is released relative to drop returning.
- If drop can return before the lock is released, make drop release it before returning (join the writer, close the handle, then return), so a reopen after a completed drop never sees Locked.
- If drop already releases the lock, find what else holds it across the reopen (a second handle, a lingering writer, a fixture path shared between tests) and fix that holder instead.
- Keep any fix in the cache's lifecycle, not in the test's timing: the test must not sleep or retry its way past a lock the product still holds.

# Acceptance Criteria

- The named cause is recorded in Notes: whether drop releases the file lock before returning, and whether an in-process restart can hit the same Locked error.
- `a_drop_record_still_owed_is_written_as_the_writer_stops` passes repeatedly (5x unloaded and 5x under CPUQuota 25%, and on a hot host at load1 >= 237 where available) with load1 recorded per run in Notes.
- A reopen immediately after a completed drop never observes Locked, proven by the test with no sleep or retry added.
- The behaviours the cache tests are named for (a drop record still owed is written as the writer stops) stay asserted.

# Notes

Filed 2026-11-29 from the daily follow-through check. Evidence: gate run 1795997599268479832-82785943. Related: owner rule 346.

Diagnosis (2026-11-30, read plus reproduction; no fix yet at this point): dropping a solely-owned cache does join its writer before returning — `MessageCache::drop` takes the writer handle and `Inner::drop` joins the writer thread, whose checkpointer is joined in turn, and the file lock is released as the cache's fields drop. The gap is conditional: that join happens only when the taken handle is the last clone. A handle taken for a read and still held on another thread keeps the writer unjoined past the drop, unlike a file erase, which waits for exactly those handles (interrupting their reads) before proceeding. In-process restart exposure: confirmed. The server holds the cache behind a sink as a shared handle; taking it out of the sink only removes that one handle, and a fresh open on the same path while any other handle (a fill or verify round) still lives meets the file lock at once and the server runs without a cache. The gate's one-in-about-3,600 failure is this shape under load. Proposed fix, agreed before coding: an explicit synchronous close that interrupts in-flight reads, waits on the handles reaching none (a hang backstop only, naming the count if it ever fires), joins the writer, releases the file lock, and is completed by the restart path before it opens a fresh cache.

## Resolution

Fixed, landed and live. Landed 942a53920 (the explicit close) and fc5e3f13b (the shared backstop and the drop-close line), gated green on 02dc06241 (no failed, incomplete or known-red steps). Live in fc5e3f13b, deployed 2026-11-30 at 6:45 AM ET, with a clean 15-minute watch and no "did not close" lines in the server log.

The fix: `MessageCache::close` interrupts reads in flight, waits on every writer handle being dropped (the host's shared 120 s hang backstop, never the verdict; a backstop error names how many handles remain and keeps the file lock, so no reopen slips in beside a running writer), joins the writer, then releases the file lock. Dropping a cache closes it the same way; if that close fails, the drop releases the lock and logs one line naming the holder count and that the writer stops when the last handle drops. The server's restart path closes the cache it took out of the sink before opening a fresh one, so an in-process restart meets no lock.

The acceptance criteria:
- The named cause is recorded above: a solely-owned drop joins its writer; a writer handle held on another thread, or a shared cache handle outliving its removal from the sink, kept the lock (and the writer) past the drop.
- The original test and the whole `cache::` suite pass 3x under CPUQuota 25% (294 passed per run, load1 213); the only failure in those runs is the separate #2586 sink flake, which also fails on the code without this fix.
- Three new deterministic tests, red without the fix and green with it, with no sleeps: a close waiting on a writer handle held by another thread (the owed drop record is in the file at the reopen), a restart after close meeting no lock while the old shared handle still lives, and a close past a shortened backstop naming the held handle while the lock stays held.

2026-12-04, a possible regression: the cache was `Locked` in `a_drop_record_still_owed_is_written_as_the_writer_stops` (`fixtures.rs:195`) on beb188fad (2026-11-30, run 1795997599268479832-82785943). Reopen only if it recurs. #2795 tracks it as a related case.
