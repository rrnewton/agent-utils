---
title: 'vibe-talk-cache-settle-wallclock-verdict: the cache test fixture''s settle() fails a test when the writer takes longer than 30 s on a crowded host'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-30T21:57:00-05:00
updated_at: 2026-12-01T02:40:00-05:00
---

# Description

Owner rule 346: no gating check may depend on wall-clock timing. On the nightly main-tip gate on b852e8566 (2026-11-30, 9:00-9:44 PM ET, beside two other full gates), `vibe-talk.test.unit` failed `cache::privacy_tests::an_erase_landing_during_a_compaction_is_compacted_too`, panicking at `vibe-talk/src/cache/fixtures.rs:140`:

    the writer did not catch up: CacheStats { ops_applied: 28, ..., rows_written: 6001, step_max_us: 4543925, writer_checkpoint_max_us: 4543923, ... }

`settle()` (fixtures.rs about lines 138-144) asserts `self.cache.quiesce_blocking(Duration::from_secs(30))`. `quiesce_blocking` (cache/mod.rs about line 2160) waits on a real condition: everything offered is applied, then the writer's background work (erased rows, compaction, the index merge, the checkpoint) goes idle. But its 30 s timeout is the test's verdict. The red's own stats show a writer that was simply slow on a crowded host, with steps and a checkpoint of about 4.5 s each over 6001 rows, not a writer that stopped.

Pre-fix check: fixtures.rs last changed 2026-11-26 (8c6b111ce), and the test on 2026-10-13 (e47f2ab2d). This is its first appearance in kept gate logs.

# Design

- `settle()`'s bound becomes a hang backstop, about 600 s. It still returns as soon as the writer is idle, and on expiry it fails with the stats as today. Test-only.
- `settle()` is the shared cache fixture, so this covers every cache test that settles.

# Acceptance Criteria

- No cache test's verdict depends on the writer finishing within a short wall-clock window; the bound is only a hang backstop.
- `an_erase_landing_during_a_compaction_is_compacted_too` and the other settling cache tests pass under load (record runs and load1).

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Evidence: the nightly gate's `vibe-talk.test.unit` step log. Related: owner rule 346.

## Resolution

Fixed in ace1dd1fd (2026-12-01, cl-flaketriage), landed as 66867a771 replayed onto main; every changed file is identical to the gated one (blob check).

- Cause: `settle()` gave the writer 30 s, and the red's own stats show a slow writer on a crowded host (steps and a checkpoint of about 4.5 s each), not a stopped one. The red test also had a second wall-clock dependency in its body: it waited up to 60 s for the first compaction to start and then went on silently, so under load both erases folded into one compaction and `compactions >= 2` failed.
- Fix, test-only: `cache::fixtures::QUIESCE_BACKSTOP` (600 s) is the one bound for a cache test's wait on the writer: `settle()`, all 68 direct `quiesce_blocking` asserts, the coverage, shadow and race tests' wait constants, the tests' barrier and channel waits, and the checkpointer probe. Each returns as soon as its condition holds. The compaction test now waits for its first compaction under the backstop and fails by name if it never starts. Waits that do not wait on the cache writer (access.rs, the sink's identity wait) are unchanged; the race test's sleep-based ordering is #2647.
- Evidence (one test, 10% CPU quota): the old 30 s settle red 2/2 ("the writer did not catch up"); the backstop alone red 2/2 at the folded-compaction assertion; this change green 3/3 (196-270 s). All 306 cache tests green, and again under a 2-CPU quota (load1 270).
- Gate pass on ace1dd1fd: 253 steps, full selection, none failed, incomplete or known-red.
