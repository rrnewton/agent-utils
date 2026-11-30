---
title: 'merge-queue-cancelled-probe-plan-assert: a_cancelled_probe_is_handled_without_blaming_the_run sees the run stop on a donor job file it read half-written, because the test rewrites that file in place'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- merge-queue
- tests
- flake-triage
created_at: 2026-11-30T13:49:00-05:00
updated_at: 2026-11-30T13:49:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/merge-queue` integration test `cli_confirm_async::a_cancelled_probe_is_handled_without_blaming_the_run` failed once, in gate 1795959789549502717-f28da91a on 6931b0878 (2026-11-29 9:19 AM ET). The change touched only `rs/Cargo.lock`. It panicked at `tests/cli_confirm_async.rs:414`, `assert_eq!(code, Some(0), "{stderr}")`, with left `Some(3)`.

The run's stderr names why it stopped:

    merge-queue: stopped: unreadable <queue>/.git/merge-queue/donor/jobs/<v3 probe job>.json: EOF while parsing ...
    merge-queue: flight-discarded: #1 discarded (the run stops); its red result (v1) is thrown away

That job is one of the probe jobs the test cancels by hand. The test kills the donor and then calls `cancel_job_file` for each probe job not yet done. That helper rewrites the job file in place with `std::fs::write`, which truncates it and then writes it. The product writes job files atomically (`donor.rs` `write`: a `.json.tmp`, then a rename), and `jobs()` reads every `*.json` and stops the run on the first one that does not parse. So when the run lists the jobs between the truncate and the write, it reads a half-written file and stops with exit 3.

Cause: the test helper's non-atomic rewrite racing the run's job listing. This comes from the log and the code; a deterministic repro has not been run yet.

# Design

- Show it first. Stop the run's listing at a chosen moment (hold the run, or rewrite through a helper that pauses between the truncate and the write on a signal), and show the run then stops with "unreadable ... EOF while parsing". No clock.
- Fix the test: `cancel_job_file` writes as the product does, to a temporary file in the same directory and then a rename, so a reader sees the old record or the new one, never a partial one.
- Decide separately whether the product should treat one unreadable job file as fatal to the whole run. If operators may edit job files by hand, as the test models, a torn read stopping the run is a product hazard too. Either way the test pins the chosen behaviour.

# Acceptance Criteria

- A deterministic repro shows a half-written job file stopping the run, and the fixed helper never produces one.
- The test passes repeatedly in `rust.merge-queue.test` runs: 25x unloaded, and on a hot host at load1 >= 237 where one is available, with load1 recorded per run.
- The test still shows that a cancelled probe ends the narrowing without blaming the run.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the robust-tests triage (item 3); the number is from coordb. Evidence: the step log kept under the gate evidence of that run. Related: owner rule 346, #2378 (another `rust.merge-queue.test` flake, separate cause).
