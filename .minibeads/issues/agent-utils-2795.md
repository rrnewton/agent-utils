---
title: 'vibe-talk-cache-erase-during-compaction: prove an erase that lands mid-compaction is never missed (the cache privacy test went red twice)'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- cache
- tests
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-04T14:37:00-05:00
---

# Description

`cache::privacy_tests::an_erase_landing_during_a_compaction_is_compacted_too` went red twice in full gates with "the writer did not catch up" (`src/cache/fixtures.rs:140`): on 1139af830 (2026-11-28, gate run 1795906260006143667-a7f89f7d) and b852e8566 (2026-12-01, gate run 1796090463723407285-64752908). #2528 tracks the wall-clock bound of that wait. But an erase that a compaction misses would be a privacy bug in the message cache that serves the owner's page, so before the red is called "only the wait", the ordering must be shown correct.

# Design

- Read the writer/compaction ordering: how an erase queued while a compaction runs is applied to the compacted output, and what the test's "caught up" condition actually waits for.
- Add a deterministic test that forces an erase to land mid-compaction (a hook or seam between the compaction's read and its write, no sleeps or wall-clock budgets), lets the compaction finish, and asserts the erased rows are gone from every store the cache keeps.

# Acceptance Criteria

- The ordering read is written up in Notes, with file:line, and either shows the erase is always applied or names the defect and fixes it.
- The deterministic test passes on the fix and goes red under a mutation that skips the erase for rows the compaction already read.
- No wall-clock waits in the new test (owner rule 346).

# Notes

Related cases seen in the same gate history (each with its gate run and log line): `cache::tests::eviction_converges_below_the_size_limit_in_a_bounded_number_of_chunks` quiesce_blocking(60 s) at `src/cache/tests.rs:2816` (1139af830, run 1795906260006143667-a7f89f7d); `cache::tests::a_drop_record_still_owed_is_written_as_the_writer_stops` "the cache opens: Locked(...)" at `src/cache/fixtures.rs:195` (beb188fad, run 1795997599268479832-82785943; possible regression of closed #2581); `message_cache_serve::a_failed_older_walk_says_so_on_the_stream_and_backs_the_view_off` at `tests/message_cache_serve.rs:73` (860ead61e, run 1795917339552883947-4cabe89d); `message_cache_serve::older_steps_after_a_drop_start_one_walk_and_the_step_is_then_served_from_the_copy` at `tests/message_cache_serve.rs:4677` (700b816fa, run 1796054157394488256-ca8a1a8d; #2598). Cross-links: #2528 (the wall-bound wait), #2286, #2598, #2616, #2794. Filed 2026-12-04 by cl-flaketriage at coordb's request (the liaison, 2026-12-04).
