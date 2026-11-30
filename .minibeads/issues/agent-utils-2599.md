---
title: 'vibe-talk-glossary-time-budget-test: the glossary query-budget test reads a wall-clock budget, so on a hot host its ten searches stop at eight'
status: open
priority: 2
issue_type: bug
assignee: cl-loading
labels:
- vibe-talk
created_at: 2026-11-30T12:10:00-05:00
updated_at: 2026-11-30T12:10:00-05:00
---

# Description

`tests/glossary_lookup.rs` `a_long_selection_with_no_evidence_stays_inside_the_query_budget` asserts that an eight-word selection with no evidence runs exactly `QUERY_BUDGET` (10) all-channel searches and stops on `query_budget`.

The search loop also stops on a wall-clock budget, checked before each search:
- `src/glossary_query.rs` `next_search_allowed` stops on `Stop::TimeBudget` once `elapsed_ms >= RETRIEVAL_TIME_BUDGET_MS`, which is 4,000 ms.
- So on a hot host the ten searches can outrun 4 s, and the loop stops early.

Seen on 2026-11-30 in two local full `cargo test --locked` runs of vibe-talk, with one test binary running about 1,500 integration tests at once:
- load1 193 and load1 177;
- each failed with "assertion left == right failed: LookupRecord { ... head: \"Zorblat seven\" ... } left: 8 right: 10".

The same test:
- passed 3 of 3 runs alone (load1 176);
- passed in each of the 14 most recent gates whose `vibe-talk.test.unit` log carries it.

It is real-time sensitive, which owner rule 346 forbids in a gating check.

# Design

Make the check count-based and independent of the wall clock. Either:
- drive the lookup with an injectable clock that the test holds still, so only `QUERY_BUDGET` can stop the loop; or
- test the stop rules on `next_search_allowed` directly (pure), and assert end-to-end only that the searches run are at most `QUERY_BUDGET` and that the stop reason is one the loop names.

Keep `RETRIEVAL_TIME_BUDGET_MS` as product behaviour. Only the test stops depending on it.

# Acceptance Criteria

- The test passes with the host above 75% CPU (rule 346). For example, a CPU-quota scope run, or 10 runs inside a full parallel `cargo test` on a loaded host, all passing.
- A negative proves it still checks the budget: the query budget raised by one makes it fail, naming the count.
- No wall-clock wait or budget remains in the test.

# Notes

Found by cl-loading during `#2426` R5a's evidence: the R5a change does not touch the glossary code. Allocated by coordb on 2026-11-30 as an issue file only, landed directly on main after R5a's gate. The fix comes later.

Related: `#2232` (the query budget), `#1250` (vibe-talk timing-robust).
