---
title: 'gh-paced-credential-rewind-test-real-time: replay test credential_get_bound_is_measured_on_the_monotonic_clock expects an exact 0.6 s of real time left and goes red under host load'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- gh-paced
- test-robustness
- hot-host
created_at: 2026-11-28T15:39:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
---

# Description

`rust.gh-paced.test` was red in the gate on fa0c21c8 (2026-11-28, ledger run 1795895628897698473-925c6007; in-log load1 176, 180-299 during the run). That head does not touch gh-paced (it changed two files of local-ci-hub). 1 of 259 cases failed:

    thread 'credential_get_bound_is_measured_on_the_monotonic_clock' panicked at gh-paced/tests/replay.rs:2161:5:
    GH-PACED WARNING [replay] git_credential budget 1 per 10 s (burst 1) per host reached; sleeping 10 s (...)
    GH-PACED ERROR [replay] cannot open pacing state: .../replay.lock is still held by another gh-paced process after 0.5257787704467773 s; that process is stopped or stuck (GH_PACED_LOCK_WAIT sets this bound); a GIT_CREDENTIAL call waits for it only within its GH_PACED_GIT_MAX_WAIT=10 s bound, which had 0.5 s left
    GH-PACED ERROR [replay] refusing to run gh without its pacing state (exit 70)

The test (`rs/gh-paced/tests/replay.rs`) runs a first credential call on a `RealRateClock` that sets the wall time back 120 s during its sleep, advances the clock by 0.6 s, and then runs a second call while a holder keeps the state lock. It asserts, against real elapsed time (`Instant`), that the wait took between 0.55 s and 0.6 s + `SLACK` (0.25 s), and that the message says the bound "had 0.6 s left". Under load the real time that passes between the clock advance and the lock wait comes out of the 0.6 s, so the message says "0.5 s left" (and the wait was 0.526 s), and the assertion that prints the message text fails. The product behaviour the test is about (the bound is measured on the monotonic clock, so a wall-clock rewind does not lengthen it) held: the call still stopped within its bound and refused with exit 70.

The step passed on gates 6edfea2b and ab3a0ae8, and a solo rerun on the unchanged fa0c21c8 passed (259/259; ledger run 1795898401957214398-59e484b0). An earlier occurrence was reported on 2026-11-21 (gate 3cb1c5d6, "pacing lock held past its 0.83 s bound under 3-gate load, exit 70"), so it recurs.

Not known: which exact assertion is at line 2161 of the gated head (on current main the lines are shifted by a few); the printed text matches the `text.contains("... which had 0.6 s left")` check.

# Design

Owner rule 346: no wall-clock pass/fail budget in a gating test.

- Drive the "time left" in this case from the test's own clock, not from real elapsed time: script the holder and the clock (as the neighbouring lock tests do with `FakeClock`/`StepClock`), so the remaining bound at the lock wait is exactly the scripted 0.6 s however slowly the host runs.
- Assert the monotonic-clock property (the stay is bounded by the monotonic clock, unaffected by the rewind) on the test clock's readings; keep any real-time reading only as a generous hang backstop, never as a lower or tight upper bound.
- Check the sibling cases in the same file that pair `Instant::now()` with `SLACK` for the same pattern.

# Acceptance Criteria

- The test passes with the host above 75% CPU on 316 hardware threads (load1 >= 237), recorded per run, and under a CPU-quota repro (for example a `systemd-run --user --scope -p CPUQuota=` run of the test binary alone).
- No assertion compares real elapsed time with a sub-second window.
- The test still fails if the bound were measured on the wall clock (a mutation or a negative case that shows it).

# Notes

Allocated by the lead coordinator on 2026-11-28 from the fa0c21c8 gate row (unassigned). Related: #2499 (the other red in the same gate: the wrkslots host census's 120 s wall bound), the owner's rule 346 on real-time-sensitive tests.
