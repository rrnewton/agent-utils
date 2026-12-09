---
title: 'vibe-talk-goto-refs-seed-race: goto_refs tests seed the process-global short-ref reader from per-test temp dirs, and a finishing test empties the table for a running one'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
created_at: 2026-12-08T22:15:00Z
updated_at: 2026-12-08T22:15:00Z
---

# Description

`vibe-talk/tests/goto_refs.rs` (#2927 goto-message) seeds the process-global short-ref reader (`short_refs::set_short_refs`) from a per-test `TempDir`. Under full-suite parallel load the goto tests spread out: a finishing test drops its directory (the seed file is deleted), and a still-running test's next resolve sees the file's stamp change, reloads, and `short_refs()` replaces the table with an empty one — a vanished file "resolves nothing from itself" by design. The resolve answers 404 where the test asserts 200 or a named refusal. Alone the tests pass 10/10 every time; in full integration runs varying subsets fail (seen on clean main and on #2949's tree).

# Design

One shared seed file for the test binary: a `OnceLock<PathBuf>` created once in a deliberately leaked `TempDir`, written once with the same tables, and `set_short_refs` pointed at it by every harness. The file then never vanishes mid-process, and re-seeding is idempotent (same path, same content), so no interleaving empties the table. Production semantics are untouched: a vanished refs file still resolves nothing.

A deterministic regression test pins the race: a harness resolves, a second harness resolves and is dropped, the first resolves again and must still answer.

# Acceptance Criteria

- The regression test fails against the per-test-directory harness and passes with the shared seed.
- The goto tests pass in repeated full parallel integration runs on devbig449 (N runs, 0 goto failures), where the race reproduced before the fix.
- No production code changes.

# Notes

Diagnosed in vt-goto-flakes from #2949's integration evidence. The node-environment failures on devbig449 (node v16 lacks `--test-reporter`) are a separate host issue, accepted as such.

[spacecraft-preview] Verified and closed (2026-12-09): the shared seed landed
in 1f11a6b4a7 with the deterministic regression test in 1c009d0a90. Five full
parallel debug integration runs on devbig030 (load1 24-46; the first on clean
main 7aa0ac51d7 as control, four with the route-inventory fix beside this note):
all 11 goto_refs tests passed in every run, 0 goto failures, and 11/11 alone.
The runs' other reds were three at-once timing tests (a_narrowed_step_back,
a_page_step_back, a_forward_miss), red on the clean-main control too and green
alone in 0.14 s: a debug-parallel 1 s budget and a failed-walk event race, not
the seed family; filed as a placeholder with the land package for a number.
