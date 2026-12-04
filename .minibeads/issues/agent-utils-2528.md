---
title: 'vibe-talk-cache-test-catchup-wall-bounds: vibe-talk cache unit tests wait for the writer to catch up within a fixed wall-clock bound that starves under host load'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- test-robustness
- hot-host
created_at: 2026-11-28T18:40:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

`vibe-talk.test.unit` was red in the gate on 1139af83 (2026-11-28, run 1795906260006143667-a7f89f7d; a wrkslots change that does not touch vibe-talk). 2 of 3602 cases failed:

    thread 'cache::privacy_tests::an_erase_landing_during_a_compaction_is_compacted_too' panicked at src/cache/fixtures.rs:140:9:
    the writer did not catch up: CacheStats { ops_applied: 28, ... batches: 25, batch_max_us: 309489, steps: 1412, step_max_us: 7150820, ... checkpoint_max_us: 1161865, writer_checkpoint_max_us: 7150819, rows_written: 6001, ... erased_channels: 2, erased_rows: 6001, compactions: 0, compaction_steps: 2, ... checkpoints_truncated: 671, ... }

    thread 'cache::tests::eviction_converges_below_the_size_limit_in_a_bounded_number_of_chunks' panicked at src/cache/tests.rs:2816:5:
    assertion failed: cache.quiesce_blocking(Duration::from_secs(60))

Both are fixed wall-clock waits for the cache writer's background work:
- `Fixture::settle` (`vibe-talk/src/cache/fixtures.rs`) asserts `quiesce_blocking(Duration::from_secs(30))`; every fixture `offer` calls it.
- The eviction test asserts `quiesce_blocking(Duration::from_secs(60))` after `maintain(Maintenance::Bounds)` on a fill over twice the 16 MiB limit.

The stats show the writer was making progress, slowly: one writer step took 7.15 s (`step_max_us`), a checkpoint 7.15 s, and no op was dropped or failed. That is starvation under load, not a stuck writer, so a 30 or 60 s wall bound turned a slow run into a failure (owner rule 346).

Only this one kept gate log shows either failure (the evidence and gate-log stores searched on 2026-11-29 hold 30 and 21 runs); the frequency over the full ledger is not known.

# Design

Owner rule 346: no wall-clock pass/fail budget in a gating test.

- Make the fixture wait on the writer's own progress condition: wait while the writer still reports pending work AND has made progress since the last check (ops applied, steps, compaction or eviction chunks advancing), and fail only when it has stopped making progress for a long window, or on a generous hang backstop (minutes) that names the last progress counters.
- If `quiesce_blocking` cannot express that, add a progress-aware wait (for example `quiesce_while_progressing`) to the cache's test surface rather than raising the constants.
- Apply the same wait to the other `quiesce_blocking(Duration::...)` assertions in the cache tests.

# Acceptance Criteria

- Both named tests pass with the host above 75% CPU on 316 hardware threads (load1 >= 237, recorded per run) and under a CPU-quota repro of the test binary alone.
- A test of the wait itself: a writer that stops making progress is reported (with its counters) by the backstop; a slow but progressing writer is waited for.
- No cache test asserts on a fixed wall-clock catch-up bound.

# Notes

Allocated by the lead coordinator on 2026-11-28 from the 1139af83 gate row (unassigned). The same gate had two other unrelated reds, classified separately (#2526 read-pause-reply walk; the #2463 typing flake). Related: #1068 (an earlier message-cache test flake under gate load, closed), the owner's rule 346.

2026-12-04, new sightings: `cache::privacy_tests::an_erase_landing_during_a_compaction_is_compacted_too` failed with "the writer did not catch up" (`src/cache/fixtures.rs:140`) on 1139af830 (2026-11-28, run 1795906260006143667-a7f89f7d) and on b852e8566 (2026-12-01, run 1796090463723407285-64752908). `cache::tests::eviction_converges_below_the_size_limit_in_a_bounded_number_of_chunks` failed in `quiesce_blocking(60 s)` (`src/cache/tests.rs:2816`) on 1139af830. This issue stays P2 and owns only the fix for the wall-bound wait (the liaison, 2026-12-04). The correctness proof (the writer/compaction ordering, and a deterministic test that lands an erase mid-compaction, with a mutation red) belongs to #2795 (P1); see it.
