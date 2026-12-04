---
title: 'wrkslotsd-validation-oracle-driver-race: parallel tests share and delete one per-process Python driver file and panic on empty JSON'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-04T03:05:00-05:00
---

# Description

`oracle()` in `rs/wrkslotsd/src/validation_recovery.rs` (around line 3562) writes the Python driver to `temp_dir()/wrkslotsd-validation-driver-{pid}.py`, named per process, and deletes it after each call. The same pattern appears at three more sites. Parallel lib tests therefore share, truncate and delete one file. A Python that starts on an empty driver exits 0 with empty stdout, and the caller panics with an `oracle json` EOF. `targets_match_python` went red in 2 of 4 full runs under load, and is green alone.

# Design

- Give each call its own driver file (pid plus case plus an atomic counter), or write it once per process (a `OnceLock`) and stop the per-call deletes.
- On a JSON-parse failure, print the child's stderr and stdout.
- Test-only change.

# Acceptance Criteria

- The oracle tests run in parallel without sharing a driver file, shown by a test that runs several oracles concurrently and checks every driver path is distinct or written once.
- A JSON-parse failure message includes the child's output.
- `targets_match_python` passes repeated full parallel runs under load.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with cl-flaketriage.

2026-12-04 (cl-flaketriage): the fix is a test-only change. `driver_file()` writes one Python driver per oracle call (process id plus the module's counter), and each call removes its own. A JSON parse failure now prints the child's stdout and stderr. The `#[ignore]`d (#2065) `frozen_disposition_historical_schema2_matches_python` also ran its negative case on the first call's driver after removing it; that case now writes its own. A new test, `concurrent_oracle_calls_never_share_a_driver_file`, shows 16 concurrent calls get distinct, whole files.

Evidence, every run in its own user scope through the disk-floor wrapper, temp files under a scratch directory:
- New code: the module's tests (`cargo test -p wrkslotsd --lib validation_recovery -- --test-threads 32`) passed 5 of 5 at a 25% CPU quota (load1 136 to 208). Clippy (release, all targets, warnings denied) and `cargo fmt --check` are clean.
- A scratch test, never committed, made oracle calls on one fixture. With all 8 calls at once: old code 3 of 3 green, new code 10 of 10. With 8 threads x 10 staggered calls at load1 about 225: old code 3 of 3 green, new code 3 of 3.
- The old code was never made red locally. Simultaneous calls all open the shared file before any removal. Staggered calls did not hit the window either.
- The ignored (#2065) `frozen_disposition_historical_schema2_matches_python`, run by hand once on the new code (`cargo test -p wrkslotsd --lib -- --ignored --exact validation_recovery::tests::frozen_disposition_historical_schema2_matches_python`), passed: 1 passed, 4.17 s, load1 about 170.
- So the change is correct by construction (no per-call file can be shared between threads), and the gate red it addresses is not reproduced. It is a race fix, not a shown fix of that red.
- This issue stays open until a gate shows the whole wrkslotsd lib suite passing (the third acceptance criterion).

2026-12-04 (cl-flaketriage): the fix landed as 074c27a60 (code) and 03af31546 (Notes), gated on cc42db9f6, ticket 1796369524611577492-ded21c4c: pass, 67 steps, nothing failed or incomplete. That gate ran the wrkslotsd lib suite in two steps (`rust.wrkslots.test`, `repository.check.wrkslots-debug-test`). `concurrent_oracle_calls_never_share_a_driver_file` and `targets_match_python` were ok in both, and nothing failed. Three of the suite's tests are `#[ignore]`d (#2065 hot-host-census-tests) and did not run:
- `validation_exclusion::tests::exclusion_begin_restore_and_fence_rollback_match_python`
- `validation_recovery::tests::checkout_facts_match_python`
- `validation_recovery::tests::frozen_disposition_historical_schema2_matches_python` (run by hand once before the gate: passed)
So the whole wrkslotsd lib suite has not yet passed in a gate. This issue stays open until a gate runs it with these three included, or #2065 settles them.
