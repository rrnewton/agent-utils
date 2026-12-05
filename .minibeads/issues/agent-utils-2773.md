---
title: 'testrun-core-compat-cache-ttl-from-before-scan: the proccpu compatibility cache stamps its entry before the scan, so a slow first scan expires it'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- testrun-core
- dagrun
- tests
- flake-triage
created_at: 2026-12-04T21:15:00-05:00
updated_at: 2026-12-04T21:15:00-05:00
---

# Description

`subtree_cpu_seconds()` in `rs/testrun-core/src/proccpu.rs` keeps a compatibility entry per process group and drops entries older than `SNAPSHOT_TTL` (500 ms). It stamps the entry with `Instant::now()` when it inserts it, BEFORE `registry.seconds(&owner)` runs the cold /proc scan. So the entry's age includes its own scan. If that first scan takes longer than 500 ms of wall time (a CPU quota, a hot host), the very next call finds the entry already expired and creates a new owner with a new key.

`proccpu::tests::native_public_compatibility_and_unusual_comm` asserts that a second call at once reuses the key, and fails with "left 2 right 1". That was seen 3 of 3 under CPUQuota=25% during #2765's runs (2026-12-04). The Python edition (`subtree_cpu_seconds` in `py/dagrun/proccpu.py`) has the same order: it stamps `now` before `owner.seconds()`. Owner rule 346: no wall-clock condition may decide a gating check.

# Design

- Stamp the entry when the reading completes, not before the scan, in both editions. Rust inserts `(owner, now)` after `registry.seconds(&owner)` returns, keeping today's insert-on-failure behaviour. Python records the entry in a `finally` after `owner.seconds()`. The TTL then means "reused within 500 ms of its last reading", which is what the cache's doc and the test intend.
- A deterministic test in each edition, with no sleeps or wall-clock budgets. Give the compatibility cache an injectable monotonic clock (a test seam it reads instead of `Instant::now()` or `time.monotonic()`). A fake scan advances the fake clock by `SNAPSHOT_TTL` plus one tick during the first reading, and the test asserts the second call reuses the key. That is red on main by construction and green with the fix.
- The existing comm test's real sleep past the TTL (to show expiry) can use the same clock instead.

# Acceptance Criteria

- The new test in each edition is red on main and green with the fix, with no real sleeps or wall-clock budgets.
- `native_public_compatibility_and_unusual_comm` passes 3 of 3 under CPUQuota=25% with the fix (it is red there on main), with runs and load1 in Notes.
- The proccpu modules of both editions pass. No assertion is weakened.

# Notes

Found by cl-flaketriage during #2765's runs (2026-12-04): the comm test was the one red of 31 per round at 25%, from the cache's ordering, not from #2765's change. The number was reserved by coordb for this slug. Related: #2765 (closed), #1595, owner rule 346.
